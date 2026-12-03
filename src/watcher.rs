use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::Result;
use notify::{Config, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use regex::Regex;

use crate::config::FroggyConfig;
use crate::parser::ParserEngine;

pub struct WatcherEngine {
    parser: ParserEngine,
    ignore_pattern: Option<String>,
    debounce: Duration,
}

impl WatcherEngine {
    pub fn new(
        output_path: impl Into<PathBuf>,
        ignore_pattern: String,
        config: &FroggyConfig,
        base_path: Option<&str>,
    ) -> Self {
        let mut parser = ParserEngine::new();
        parser.set_output_path(output_path);

        let mut runtime_extension = config.runtime_extension();
        if let Some(base_path) = base_path {
            runtime_extension["basePath"] = serde_json::Value::String(base_path.to_string());
        }
        parser.configure_metadata(
            &config.title,
            &config.version,
            &config.description,
            config
                .servers
                .iter()
                .map(|server| server.to_openapi())
                .collect(),
            runtime_extension,
        );

        WatcherEngine {
            parser,
            ignore_pattern: if ignore_pattern.is_empty() {
                None
            } else {
                Some(ignore_pattern)
            },
            debounce: Duration::from_millis(300),
        }
    }

    pub async fn start(&mut self, directory: &Path) -> Result<()> {
        println!("🚀 Initializing FroggyDocs scan...");

        let (tx, rx) = std::sync::mpsc::channel::<notify::Result<notify::Event>>();
        let mut watcher = RecommendedWatcher::new(tx, Config::default())?;
        watcher.watch(directory, RecursiveMode::Recursive)?;

        self.initial_scan(directory);

        let (event_tx, mut event_rx) =
            tokio::sync::mpsc::unbounded_channel::<(PathBuf, EventKind)>();
        std::thread::spawn(move || {
            for event in rx.into_iter().flatten() {
                for path in event.paths {
                    let _ = event_tx.send((path, event.kind));
                }
            }
        });

        let absolute = directory
            .canonicalize()
            .unwrap_or_else(|_| directory.to_path_buf());
        println!("👀 Watching for changes in: {}...\n", absolute.display());

        let mut pending: HashMap<PathBuf, (EventKind, Instant)> = HashMap::new();
        let mut ticker = tokio::time::interval(Duration::from_millis(50));

        loop {
            tokio::select! {
                maybe = event_rx.recv() => {
                    let Some((path, kind)) = maybe else { break };
                    if self.should_ignore(&path) {
                        continue;
                    }
                    pending.insert(path, (kind, Instant::now()));
                }
                _ = ticker.tick() => {
                    let now = Instant::now();
                    let mut ready: Vec<(PathBuf, EventKind)> = Vec::new();
                    pending.retain(|path, (kind, since)| {
                        if now.duration_since(*since) >= self.debounce {
                            ready.push((path.clone(), *kind));
                            false
                        } else {
                            true
                        }
                    });
                    for (path, kind) in ready {
                        self.handle_change(&path, kind);
                    }
                }
            }
        }

        Ok(())
    }

    fn initial_scan(&mut self, directory: &Path) {
        for entry in walkdir::WalkDir::new(directory).follow_links(false) {
            let Ok(entry) = entry else { continue };
            if !entry.file_type().is_file() {
                continue;
            }
            let path = entry.path();
            if !self.should_ignore(path) {
                self.parser.parse_file(path, false);
            }
        }
        self.parser.write_output();
        println!("✅ Initial scan complete.\n");
    }

    fn handle_change(&mut self, path: &Path, kind: EventKind) {
        match kind {
            EventKind::Create(_) | EventKind::Modify(_) => {
                self.parser.parse_file(path, true);
            }
            EventKind::Remove(_) => {
                println!(
                    "🗑️  Removing documentation for: {}",
                    path.file_name().unwrap_or_default().to_string_lossy()
                );
                self.parser.remove_file(path, true);
            }
            _ => {}
        }
    }

    fn should_ignore(&self, path: &Path) -> bool {
        let normalized = path.to_string_lossy().replace('\\', "/");
        if normalized.contains("/.dart_tool/")
            || normalized.contains("/frontend/")
            || normalized.contains("/node_modules/")
            || normalized.contains("/.git/")
            || normalized.ends_with(".json")
            || normalized.ends_with(".md")
        {
            return true;
        }

        if let Some(pattern) = &self.ignore_pattern {
            let regex_pattern = pattern
                .replace('.', r"\.")
                .replace('*', ".*")
                .replace('?', ".");
            if let Ok(regex) = Regex::new(&regex_pattern) {
                if regex.is_match(&normalized) {
                    return true;
                }
            }
        }

        false
    }
}
