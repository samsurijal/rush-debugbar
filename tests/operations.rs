use rust_debugbar::{DebugConfig, DebugLayer, DebugState, RecordFilter, current, measure};
use std::io::{Read, Write};
use tracing_subscriber::layer::SubscriberExt;

fn dev() -> DebugState {
    DebugState::new(DebugConfig::default()).unwrap()
}

#[tokio::test]
async fn async_operation_collects_events() {
    let subscriber = tracing_subscriber::registry().with(DebugLayer::new());
    let _guard = tracing::subscriber::set_default(subscriber);

    let state = dev();
    let total = state
        .record("sync invoices", async {
            tracing::info!(count = 3, "fetched invoices");
            measure!("sum", (1..=3).sum::<u32>())
        })
        .await;
    assert_eq!(total, 6);

    let records = state.list();
    assert_eq!(records.len(), 1);
    let r = &records[0];
    assert_eq!(r.kind, "operation");
    assert_eq!(r.method, "OP");
    assert_eq!(r.path, "sync invoices");
    assert_eq!(r.status, 200);
    assert!(
        r.events
            .iter()
            .any(|e| e.kind == "log" && e.label == "fetched invoices")
    );
    assert!(
        r.events
            .iter()
            .any(|e| e.kind == "timer" && e.label == "sum")
    );
    assert!(r.events.iter().any(|e| e.kind == "operation"));
}

#[tokio::test]
async fn record_result_marks_errors() {
    let state = dev();
    let result: Result<(), String> = state
        .record_result("upload", async { Err("disk full".to_string()) })
        .await;
    assert!(result.is_err());
    let r = &state.list()[0];
    assert_eq!(r.status, 500);
    assert_eq!(r.summary.error_count, 2); // the logged error and the 500
    assert!(r.events.iter().any(|e| e.label == "disk full"));
}

#[test]
fn sync_operation_sets_current_context() {
    let state = dev();
    let id = state.record_sync("click save", || {
        let ctx = current().expect("context inside record_sync");
        ctx.log("info", "saving");
        ctx.id.clone()
    });
    let r = &state.list()[0];
    assert_eq!(r.id, id);
    assert!(r.events.iter().any(|e| e.label == "saving"));
}

#[test]
fn panics_are_recorded_and_resumed() {
    let state = dev();
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        state.record_sync("render frame", || {
            if std::hint::black_box(true) {
                panic!("texture missing");
            }
        })
    }));
    assert!(outcome.is_err(), "the panic must reach the caller");
    let r = &state.list()[0];
    assert_eq!(r.status, 500);
    assert_eq!(r.panic.as_ref().unwrap().message, "texture missing");
}

#[test]
fn manual_operation_with_category() {
    let state = dev();
    let mut op = state.begin("import file").category("IMPORT");
    op.context().log("warn", "skipped 2 rows");
    op.set_status(207);
    op.finish();

    // Dropping without finish also records.
    {
        let _op = state.begin("dropped");
    }

    let list = state.list();
    assert_eq!(list.len(), 2);
    let import = list.iter().find(|r| r.path == "import file").unwrap();
    assert_eq!(import.method, "IMPORT");
    assert_eq!(import.status, 207);

    let ops = RecordFilter {
        kind: Some("operation".into()),
        ..RecordFilter::default()
    };
    assert_eq!(state.summaries(&ops).len(), 2);
    let http = RecordFilter {
        kind: Some("http".into()),
        ..RecordFilter::default()
    };
    assert!(state.summaries(&http).is_empty());
}

#[test]
fn disabled_state_records_nothing() {
    let state = DebugState::new(DebugConfig {
        enabled: false,
        ..DebugConfig::default()
    })
    .unwrap();
    assert_eq!(state.record_sync("noop", || 5), 5);
    drop(state.begin("manual"));
    assert!(state.list().is_empty());
}

fn http_get(addr: std::net::SocketAddr, path: &str) -> String {
    let mut stream = std::net::TcpStream::connect(addr).unwrap();
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut out = String::new();
    stream.read_to_string(&mut out).unwrap();
    out
}

#[test]
fn standalone_dashboard_without_tokio() {
    // Plain #[test]: no runtime here, as in a GUI application.
    let state = dev();
    state.record_sync("startup", || ());
    let server = state.spawn_dashboard("127.0.0.1:0").unwrap();
    let addr = server.local_addr();
    assert!(server.url().ends_with("/__debugbar"));

    let list = http_get(addr, "/__debugbar/requests");
    assert!(list.starts_with("HTTP/1.1 200"), "{list}");
    assert!(list.contains("\"startup\""));

    let root = http_get(addr, "/");
    assert!(root.starts_with("HTTP/1.1 307"), "{root}");

    server.shutdown();
    assert!(std::net::TcpStream::connect(addr).is_err() || http_get(addr, "/").is_empty());
}

#[cfg(feature = "sqlx")]
#[tokio::test]
async fn explain_against_postgres() {
    // Runs only when a database is provided, e.g.
    // DEBUGBAR_TEST_DATABASE_URL=postgres://user:pass@localhost/postgres
    let Ok(url) = std::env::var("DEBUGBAR_TEST_DATABASE_URL") else {
        eprintln!("skipped: DEBUGBAR_TEST_DATABASE_URL is not set");
        return;
    };
    let options: sqlx::postgres::PgConnectOptions = url.parse().unwrap();

    let plain = rust_debugbar::explain::run(&options, "SELECT count(*) FROM pg_catalog.pg_class")
        .await
        .unwrap();
    assert_eq!(plain.mode, "plain");
    assert!(plain.plan.contains("pg_class"), "{}", plain.plan);

    let generic = rust_debugbar::explain::run(
        &options,
        "SELECT c.relname FROM pg_catalog.pg_class c \
         JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
         WHERE c.relname = $1 AND n.nspname = $2",
    )
    .await
    .unwrap();
    assert_eq!(generic.mode, "generic");
    assert!(generic.plan.contains("$1"), "{}", generic.plan);

    // Writes are refused before reaching the server.
    assert!(
        rust_debugbar::explain::run(&options, "DELETE FROM pg_catalog.pg_class")
            .await
            .is_err()
    );
}
