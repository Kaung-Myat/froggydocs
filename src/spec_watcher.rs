use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use notify::{Config, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use serde_json::Value;

use crate::openapi::OpenApiSpecLoader;

pub async fn watch_spec_file(
    loader: OpenApiSpecLoader,
    output_path: PathBuf,
    source_path: PathBuf,
) -> Result<()> {
    println!("Watching OpenAPI specification: {}", source_path.display());

    let parent = source_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();
    let (tx, rx) = std::sync::mpsc::channel::<notify::Result<notify::Event>>();
    let mut watcher = RecommendedWatcher::new(tx, Config::default())?;
    watcher.watch(&parent, RecursiveMode::NonRecursive)?;

    let (event_tx, mut event_rx) = tokio::sync::mpsc::unbounded_channel::<EventKind>();
    let canonical_source = source_path
        .canonicalize()
        .unwrap_or_else(|_| source_path.clone());
    std::thread::spawn(move || {
        for event in rx.into_iter().flatten() {
            for path in event.paths {
                let canonical = path.canonicalize().unwrap_or_else(|_| path.clone());
                if canonical == canonical_source {
                    let _ = event_tx.send(event.kind);
                }
            }
        }
    });

    let in_progress = Arc::new(AtomicBool::new(false));
    let debounce = Duration::from_millis(300);
    let mut debounce_handle: Option<tokio::task::JoinHandle<()>> = None;

    loop {
        let Some(kind) = event_rx.recv().await else {
            break;
        };
        if matches!(kind, EventKind::Remove(_)) {
            warn("Specification was removed; retaining the last valid document.");
            continue;
        }

        if let Some(handle) = debounce_handle.take() {
            handle.abort();
        }
        let loader = loader.clone();
        let output_path = output_path.clone();
        let source_path = source_path.clone();
        let in_progress = in_progress.clone();
        debounce_handle = Some(tokio::spawn(async move {
            tokio::time::sleep(debounce).await;
            reload(
                &loader,
                &output_path,
                loader.load_file(&source_path),
                &in_progress,
            )
            .await;
        }));
    }

    Ok(())
}

pub async fn watch_spec_url(
    loader: OpenApiSpecLoader,
    output_path: PathBuf,
    uri: String,
    headers: HashMap<String, String>,
    interval: Duration,
) {
    println!(
        "Polling OpenAPI specification every {}s: {uri}",
        interval.as_secs()
    );
    let in_progress = Arc::new(AtomicBool::new(false));
    let mut ticker = tokio::time::interval(interval);
    loop {
        ticker.tick().await;
        reload(
            &loader,
            &output_path,
            loader.load_url(&uri, &headers),
            &in_progress,
        )
        .await;
    }
}

async fn reload<F>(
    loader: &OpenApiSpecLoader,
    output_path: &Path,
    load: F,
    in_progress: &AtomicBool,
) where
    F: std::future::Future<Output = Result<Value>>,
{
    if in_progress.swap(true, Ordering::SeqCst) {
        return;
    }
    match load.await {
        Ok(spec) => match loader.write(&spec, output_path) {
            Ok(true) => println!("OpenAPI specification updated."),
            Ok(false) => {}
            Err(error) => warn(&format!("Unable to reload specification: {error}")),
        },
        Err(error) => warn(&format!("Unable to reload specification: {error}")),
    }
    in_progress.store(false, Ordering::SeqCst);
}

fn warn(message: &str) {
    eprintln!("Warning: {message}");
}
