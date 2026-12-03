use std::path::Path;

use rust_embed::RustEmbed;

#[derive(RustEmbed)]
#[folder = "frontend/web/"]
pub struct Assets;

/// Resolve a web asset to its bytes and content type.
///
/// Resolution order matches the original Dart behavior: an explicit
/// `FROGGY_DOCS_WEB_DIR` override wins, then local `frontend/web` and
/// `frontend/deploy/web` directories, and finally the embedded copy that ships
/// inside the binary.
pub fn get_asset(path: &str) -> Option<(Vec<u8>, String)> {
    let normalized = normalize(path)?;

    if let Some(dir) = std::env::var("FROGGY_DOCS_WEB_DIR")
        .ok()
        .filter(|value| !value.trim().is_empty())
    {
        if let Some(bytes) = read_disk(Path::new(&dir).join(&normalized)) {
            return Some((bytes, content_type(&normalized)));
        }
    }

    if let Some(bytes) = read_disk(Path::new("frontend/web").join(&normalized)) {
        return Some((bytes, content_type(&normalized)));
    }
    if let Some(bytes) = read_disk(Path::new("frontend/deploy/web").join(&normalized)) {
        return Some((bytes, content_type(&normalized)));
    }

    Assets::get(&normalized).map(|file| (file.data.into_owned(), content_type(&normalized)))
}

/// Iterate over every embedded asset path. Used by the static site exporter.
pub fn embedded_paths() -> Vec<String> {
    Assets::iter().map(|path| path.to_string()).collect()
}

pub fn get_embedded(path: &str) -> Option<(Vec<u8>, String)> {
    let normalized = normalize(path)?;
    Assets::get(&normalized).map(|file| (file.data.into_owned(), content_type(&normalized)))
}

fn read_disk(path: impl AsRef<Path>) -> Option<Vec<u8>> {
    std::fs::read(path).ok()
}

fn normalize(path: &str) -> Option<String> {
    let normalized = path.trim_start_matches('/').replace('\\', "/");
    if normalized == ".." || normalized.starts_with("../") {
        return None;
    }
    Some(if normalized.is_empty() {
        "index.html".to_string()
    } else {
        normalized
    })
}

pub fn content_type(path: &str) -> String {
    let ext = path
        .rsplit('.')
        .next()
        .map(|value| value.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "html" => "text/html",
        "css" => "text/css",
        "js" => "application/javascript",
        "json" => "application/json",
        "svg" => "image/svg+xml",
        "ico" => "image/x-icon",
        _ => "application/octet-stream",
    }
    .to_string()
}
