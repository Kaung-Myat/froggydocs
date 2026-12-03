use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use clap::{Parser, Subcommand};
use serde_json::Value;

use crate::config::{normalize_base_path, FroggyConfig};
use crate::openapi::OpenApiSpecLoader;
use crate::parser::ParserEngine;
use crate::server::{start_server, ServerConfig};
use crate::spec_watcher::{watch_spec_file, watch_spec_url};
use crate::watcher::WatcherEngine;

#[derive(Parser)]
#[command(
    name = "froggy-docs",
    version,
    about = "Universal OpenAPI documentation, testing, live proxying, and static deployment."
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand)]
pub enum Command {
    /// Start server with live documentation
    Serve(CommandArgs),
    /// Watch for changes and regenerate docs
    Watch(CommandArgs),
    /// Generate a complete deployable static site
    Build(CommandArgs),
}

#[derive(clap::Args)]
pub struct CommandArgs {
    /// Port for server
    #[arg(short = 'p', long)]
    pub port: Option<u16>,

    /// Proxy API requests to this URL (e.g., http://localhost:3000)
    #[arg(short = 'x', long)]
    pub proxy: Option<String>,

    /// Specification JSON path, or static directory for build
    #[arg(short = 'o', long)]
    pub output: Option<String>,

    /// Static build output directory (default: dist)
    #[arg(long)]
    pub dist: Option<String>,

    /// Documentation URL base path (e.g., /docs/api/)
    #[arg(long = "base-path")]
    pub base_path: Option<String>,

    /// Glob pattern for paths to exclude from watching
    #[arg(long)]
    pub ignore: Option<String>,

    /// Project directory to scan (default: current directory)
    #[arg(long)]
    pub project: Option<String>,

    /// Local OpenAPI 3.0/3.1 JSON or YAML file
    #[arg(long)]
    pub spec: Option<String>,

    /// HTTP/HTTPS URL that returns an OpenAPI 3.0/3.1 document
    #[arg(long = "spec-url")]
    pub spec_url: Option<String>,

    /// Environment variable containing one Name: Value request header
    #[arg(long = "spec-header-env")]
    pub spec_header_env: Option<String>,

    /// Seconds between --spec-url reload checks (default: 10)
    #[arg(long = "spec-poll-interval")]
    pub spec_poll_interval: Option<u64>,

    /// Address to bind the docs server to (default: 127.0.0.1)
    #[arg(long, default_value = "127.0.0.1")]
    pub host: String,
}

pub async fn run(cli: Cli) -> Result<()> {
    match cli.command {
        Command::Serve(args) => serve(args).await,
        Command::Watch(args) => watch(args).await,
        Command::Build(args) => build(args).await,
    }
}

#[derive(Debug, Clone, PartialEq)]
enum InputKind {
    Annotations,
    File,
    Url,
}

#[derive(Debug, Clone)]
struct InputSource {
    kind: InputKind,
    value: String,
}

struct Resolved {
    config: FroggyConfig,
    source: InputSource,
    output_path: PathBuf,
    dist_path: PathBuf,
    base_path: String,
    ignore_pattern: String,
    poll_interval: Duration,
    remote_headers: HashMap<String, String>,
}

struct ExternalSpecContext {
    source: InputSource,
    loader: OpenApiSpecLoader,
    output_file: PathBuf,
    headers: HashMap<String, String>,
}

async fn serve(args: CommandArgs) -> Result<()> {
    let resolved = resolve(&args)?;
    let config = &resolved.config;
    let port = args.port.unwrap_or(config.port);
    let proxy_url = args
        .proxy
        .clone()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| config.proxy_url.clone());

    let mut external: Option<ExternalSpecContext> = None;
    if resolved.source.kind == InputKind::Annotations {
        generate_specification(
            config,
            &resolved.output_path,
            Path::new("."),
            Some(&resolved.base_path),
            None,
        )?;
    } else {
        external = Some(
            load_external_spec(
                config,
                &resolved.source,
                &resolved.base_path,
                &resolved.output_path,
                &resolved.remote_headers,
            )
            .await?,
        );
    }

    println!("🐸 Starting FroggyDocs server with live reload...");
    if !proxy_url.is_empty() {
        println!("🔄 Proxy enabled: API requests will be forwarded to {proxy_url}");
    }

    start_server(ServerConfig::new(
        proxy_url,
        resolved.base_path.clone(),
        Some(resolved.output_path.clone()),
        args.host.clone(),
        port,
    ))
    .await?;

    match external {
        None => {
            WatcherEngine::new(
                resolved.output_path.clone(),
                resolved.ignore_pattern.clone(),
                config,
                Some(&resolved.base_path),
            )
            .start(Path::new("."))
            .await?;
        }
        Some(context) => {
            if context.source.kind == InputKind::File {
                watch_spec_file(
                    context.loader,
                    context.output_file.clone(),
                    PathBuf::from(&context.source.value),
                )
                .await?;
            } else {
                watch_spec_url(
                    context.loader,
                    context.output_file.clone(),
                    context.source.value.clone(),
                    context.headers,
                    resolved.poll_interval,
                )
                .await;
            }
        }
    }

    Ok(())
}

async fn watch(args: CommandArgs) -> Result<()> {
    let resolved = resolve(&args)?;
    if resolved.source.kind == InputKind::Annotations {
        println!("🐸 FroggyDocs is watching your API project...");
        WatcherEngine::new(
            resolved.output_path.clone(),
            resolved.ignore_pattern.clone(),
            &resolved.config,
            Some(&resolved.base_path),
        )
        .start(Path::new("."))
        .await?;
    } else {
        let context = load_external_spec(
            &resolved.config,
            &resolved.source,
            &resolved.base_path,
            &resolved.output_path,
            &resolved.remote_headers,
        )
        .await?;
        if context.source.kind == InputKind::File {
            watch_spec_file(
                context.loader,
                context.output_file.clone(),
                PathBuf::from(&context.source.value),
            )
            .await?;
        } else {
            watch_spec_url(
                context.loader,
                context.output_file.clone(),
                context.source.value.clone(),
                context.headers,
                resolved.poll_interval,
            )
            .await;
        }
    }
    Ok(())
}

async fn build(args: CommandArgs) -> Result<()> {
    let resolved = resolve(&args)?;
    println!("🐸 Building deployable FroggyDocs site...");

    let spec_file: PathBuf;
    let mut external_loader: Option<OpenApiSpecLoader> = None;
    if resolved.source.kind == InputKind::Annotations {
        generate_specification(
            &resolved.config,
            &resolved.output_path,
            Path::new("."),
            Some(&resolved.base_path),
            Some(&resolved.dist_path),
        )?;
        spec_file = resolved.output_path.clone();
    } else {
        let context = load_external_spec(
            &resolved.config,
            &resolved.source,
            &resolved.base_path,
            &resolved.output_path,
            &resolved.remote_headers,
        )
        .await?;
        spec_file = context.output_file.clone();
        external_loader = Some(context.loader);
    }

    let result = export_static_site(&spec_file, &resolved.dist_path);
    drop(external_loader);
    result?;

    println!(
        "✅ Build complete. Static site: {}",
        std::path::absolute(&resolved.dist_path)?.display()
    );
    println!(
        "📄 Specification: {}",
        std::path::absolute(&resolved.output_path)?.display()
    );
    println!("🌐 Deployment base path: {}", resolved.base_path);
    Ok(())
}

fn resolve(args: &CommandArgs) -> Result<Resolved> {
    let project_path = args.project.clone().unwrap_or_default();
    let spec_argument = args.spec.clone().unwrap_or_default();
    let spec_url_argument = args.spec_url.clone().unwrap_or_default();

    let explicit_sources = [&project_path, &spec_argument, &spec_url_argument]
        .iter()
        .filter(|value| !value.trim().is_empty())
        .count();
    if explicit_sources > 1 {
        bail!("Choose only one input source: --project, --spec, or --spec-url.");
    }

    if !project_path.is_empty() {
        let resolved = std::path::absolute(project_path.trim())?;
        if !resolved.is_dir() {
            bail!("Project directory does not exist: {}", resolved.display());
        }
        std::env::set_current_dir(&resolved)?;
    }

    let config = FroggyConfig::load(Path::new("."))?;
    let source = resolve_input_source(&project_path, &spec_argument, &spec_url_argument, &config)?;

    let explicit_output = args.output.is_some();
    let output_argument = args.output.clone().unwrap_or_default();
    let output_is_json = output_argument.to_ascii_lowercase().ends_with(".json");
    let output_path = if explicit_output && output_is_json {
        PathBuf::from(&output_argument)
    } else {
        PathBuf::from(&config.spec_output)
    };

    let explicit_dist = args.dist.clone().unwrap_or_default();
    let dist_path = if !explicit_dist.is_empty() {
        PathBuf::from(&explicit_dist)
    } else if explicit_output && !output_is_json {
        PathBuf::from(&output_argument)
    } else {
        PathBuf::from(&config.output_directory)
    };

    let base_path = match args.base_path.clone() {
        Some(value) if !value.is_empty() => normalize_base_path(&value),
        _ => config.base_path.clone(),
    };

    let ignore_pattern = args.ignore.clone().unwrap_or_default();

    let header_env = match args.spec_header_env.clone() {
        Some(value) if !value.is_empty() => value,
        _ => {
            if source.kind == InputKind::Url {
                config.spec_header_environment.clone()
            } else {
                String::new()
            }
        }
    };
    let remote_headers = load_spec_headers(&header_env, &source)?;

    let poll_interval_secs = args
        .spec_poll_interval
        .map(|value| value as i64)
        .unwrap_or(config.spec_poll_interval_seconds as i64);
    if poll_interval_secs < 2 {
        bail!("--spec-poll-interval must be an integer of at least 2 seconds.");
    }

    Ok(Resolved {
        config,
        source,
        output_path,
        dist_path,
        base_path,
        ignore_pattern,
        poll_interval: Duration::from_secs(poll_interval_secs as u64),
        remote_headers,
    })
}

fn resolve_input_source(
    project: &str,
    spec: &str,
    spec_url: &str,
    config: &FroggyConfig,
) -> Result<InputSource> {
    if !spec.trim().is_empty() {
        return Ok(InputSource {
            kind: InputKind::File,
            value: std::path::absolute(spec.trim())?
                .to_string_lossy()
                .to_string(),
        });
    }
    if !spec_url.trim().is_empty() {
        return Ok(InputSource {
            kind: InputKind::Url,
            value: spec_url.trim().to_string(),
        });
    }
    if !project.trim().is_empty() {
        return Ok(InputSource {
            kind: InputKind::Annotations,
            value: String::new(),
        });
    }

    let configured_sources = [&config.spec_path, &config.spec_url]
        .iter()
        .filter(|value| !value.trim().is_empty())
        .count();
    if configured_sources > 1 {
        bail!("froggy_docs.yaml input must define only one of spec or specUrl.");
    }
    if !config.spec_path.trim().is_empty() {
        return Ok(InputSource {
            kind: InputKind::File,
            value: std::path::absolute(config.spec_path.trim())?
                .to_string_lossy()
                .to_string(),
        });
    }
    if !config.spec_url.trim().is_empty() {
        return Ok(InputSource {
            kind: InputKind::Url,
            value: config.spec_url.trim().to_string(),
        });
    }
    Ok(InputSource {
        kind: InputKind::Annotations,
        value: String::new(),
    })
}

fn load_spec_headers(
    environment_name: &str,
    source: &InputSource,
) -> Result<HashMap<String, String>> {
    if environment_name.trim().is_empty() {
        return Ok(HashMap::new());
    }
    if source.kind != InputKind::Url {
        bail!("--spec-header-env can only be used with --spec-url.");
    }

    let raw = std::env::var(environment_name.trim()).map_err(|_| {
        anyhow!(
            "Environment variable {} is missing or empty.",
            environment_name.trim()
        )
    })?;
    if raw.trim().is_empty() {
        bail!(
            "Environment variable {} is missing or empty.",
            environment_name.trim()
        );
    }
    if raw.contains('\n') || raw.contains('\r') {
        bail!("Specification request header cannot contain newlines.");
    }

    let separator = raw.find(':');
    match separator {
        Some(index) if index > 0 && index < raw.len() - 1 => {
            let mut headers = HashMap::new();
            headers.insert(
                raw[..index].trim().to_string(),
                raw[index + 1..].trim().to_string(),
            );
            Ok(headers)
        }
        _ => bail!(
            "{} must contain a header in Name: Value format.",
            environment_name.trim()
        ),
    }
}

async fn load_external_spec(
    config: &FroggyConfig,
    source: &InputSource,
    base_path: &str,
    output_path: &Path,
    headers: &HashMap<String, String>,
) -> Result<ExternalSpecContext> {
    if source.kind == InputKind::File {
        let source_absolute = std::path::absolute(&source.value)?;
        let output_absolute = std::path::absolute(output_path)?;
        if source_absolute == output_absolute {
            bail!("The generated --output path must be different from the --spec source file.");
        }
    }

    let loader = OpenApiSpecLoader::new(
        base_path,
        config.default_environment.clone(),
        config
            .servers
            .iter()
            .map(|server| server.to_openapi())
            .collect(),
    );

    let specification = match source.kind {
        InputKind::File => loader.load_file(Path::new(&source.value)).await?,
        InputKind::Url => loader.load_url(&source.value, headers).await?,
        InputKind::Annotations => unreachable!(),
    };
    loader.write(&specification, output_path)?;
    println!("Loaded OpenAPI specification from {}", source.value);

    Ok(ExternalSpecContext {
        source: source.clone(),
        loader,
        output_file: output_path.to_path_buf(),
        headers: headers.clone(),
    })
}

fn generate_specification(
    config: &FroggyConfig,
    output_path: &Path,
    directory: &Path,
    base_path: Option<&str>,
    excluded_directory: Option<&Path>,
) -> Result<()> {
    let mut parser = ParserEngine::new();
    let mut runtime_extension = config.runtime_extension();
    if let Some(base_path) = base_path {
        runtime_extension["basePath"] = Value::String(base_path.to_string());
    }
    parser.set_output_path(output_path);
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

    scan_project(&mut parser, directory, excluded_directory);
    Ok(())
}

fn scan_project(parser: &mut ParserEngine, directory: &Path, excluded: Option<&Path>) {
    let excluded =
        excluded.map(|path| std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf()));
    for entry in walkdir::WalkDir::new(directory).follow_links(false) {
        let Ok(entry) = entry else { continue };
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path();
        let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
        if let Some(excluded) = &excluded {
            if absolute.starts_with(excluded) {
                continue;
            }
        }
        let normalized = path.to_string_lossy().replace('\\', "/");
        if !should_ignore_path(&normalized) {
            parser.parse_file(path, false);
        }
    }
    parser.write_output();
}

fn should_ignore_path(path: &str) -> bool {
    path.contains("/.dart_tool/")
        || path.contains("/frontend/")
        || path.contains("/node_modules/")
        || path.contains("/.git/")
        || path.ends_with(".json")
        || path.ends_with(".md")
}

fn export_static_site(spec_file: &Path, dist_path: &Path) -> Result<()> {
    const FIXED_ASSETS: [&str; 5] = [
        "index.html",
        "app.js",
        "styles.css",
        "token_storage.js",
        "favicon.ico",
    ];

    let disk_root = std::env::var("FROGGY_DOCS_WEB_DIR")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .map(PathBuf::from);

    if let Some(root) = &disk_root {
        if !root.is_dir() {
            bail!(
                "Configured FroggyDocs web assets were not found: {}",
                root.display()
            );
        }
    }

    std::fs::create_dir_all(dist_path)?;

    for name in FIXED_ASSETS {
        let bytes = match &disk_root {
            Some(root) => {
                let source = root.join(name);
                if !source.exists() {
                    bail!("Required web asset is missing: {}", source.display());
                }
                std::fs::read(&source)?
            }
            None => crate::assets::get_embedded(name)
                .map(|(bytes, _)| bytes)
                .ok_or_else(|| anyhow!("Required web asset is missing: {name}"))?,
        };
        std::fs::write(dist_path.join(name), bytes)?;
    }

    match &disk_root {
        Some(root) => {
            let images = root.join("images");
            if images.is_dir() {
                for entry in walkdir::WalkDir::new(&images) {
                    let Ok(entry) = entry else { continue };
                    if entry.file_type().is_file() {
                        let relative = entry.path().strip_prefix(root)?;
                        let target = dist_path.join(relative);
                        if let Some(parent) = target.parent() {
                            std::fs::create_dir_all(parent)?;
                        }
                        std::fs::copy(entry.path(), &target)?;
                    }
                }
            }
        }
        None => {
            for path in crate::assets::embedded_paths() {
                if path.starts_with("images/") {
                    if let Some((bytes, _)) = crate::assets::get_embedded(&path) {
                        let target = dist_path.join(&path);
                        if let Some(parent) = target.parent() {
                            std::fs::create_dir_all(parent)?;
                        }
                        std::fs::write(target, bytes)?;
                    }
                }
            }
        }
    }

    std::fs::copy(spec_file, dist_path.join("froggy_docs.json"))?;
    Ok(())
}
