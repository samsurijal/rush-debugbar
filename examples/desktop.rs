//! Using the debugbar in an application that does not serve HTTP: a desktop
//! or mobile app, a CLI tool or a worker.
//!
//! ```text
//! cargo run --example desktop
//! ```
//!
//! Then open the printed URL. Every simulated user action appears as an
//! operation, with its logs, timers and warnings.

use rust_debugbar::{DebugConfig, DebugLayer, DebugState, measure};
use std::time::Duration;
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};

/// Stands in for a GUI framework's event handler (egui, iced, Slint, ...).
fn on_click_save(debugbar: &DebugState, document: &str) -> bool {
    debugbar.record_sync("click: save", || {
        tracing::info!(document, "saving document");
        measure!("serialize", std::thread::sleep(Duration::from_millis(15)));
        true
    })
}

/// Stands in for async work such as a sync with a server.
async fn sync_contacts(debugbar: &DebugState) -> Result<usize, String> {
    debugbar
        .record_result("sync contacts", async {
            tracing::info!("downloading contacts");
            let ctx = rust_debugbar::current().expect("inside an operation");
            for page in 1..=4 {
                // Simulated statements; real SQLx queries are captured by DebugLayer.
                ctx.query("SELECT * FROM contacts WHERE page = $1", 1.4, Some(50));
                tokio::time::sleep(Duration::from_millis(20)).await;
                tracing::debug!(page, "page stored");
            }
            Ok(200)
        })
        .await
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    tracing_subscriber::registry()
        .with(tracing_subscriber::fmt::layer())
        .with(DebugLayer::new())
        .init();

    let debugbar = DebugState::new(DebugConfig {
        // No HTML pages here, so there is nothing to inject a toolbar into.
        inject_toolbar: false,
        ..DebugConfig::default()
    })
    .expect("valid configuration");

    // Runs on its own thread; a GUI main loop can keep the main thread.
    let dashboard = debugbar.spawn_dashboard("127.0.0.1:9900")?;
    println!("Debugbar dashboard: {}", dashboard.url());
    println!("Simulating user actions every 3 seconds. Press Ctrl+C to stop.");

    loop {
        on_click_save(&debugbar, "notes.md");
        match sync_contacts(&debugbar).await {
            Ok(n) => tracing::info!(contacts = n, "sync finished"),
            Err(e) => tracing::error!(error = %e, "sync failed"),
        }

        let import = debugbar.begin("import photos").category("JOB");
        import
            .context()
            .log("warn", "3 files skipped: unsupported format");
        import.finish();

        tokio::time::sleep(Duration::from_secs(3)).await;
    }
}
