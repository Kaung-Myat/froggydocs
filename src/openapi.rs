use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use futures_util::StreamExt;
use serde_json::{Map, Value};

pub const MAX_OPENAPI_BYTES: usize = 10 * 1024 * 1024;
const OPENAPI_REQUEST_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Clone)]
pub struct OpenApiSpecLoader {
    base_path: String,
    default_environment: String,
    configured_servers: Vec<Value>,
    client: reqwest::Client,
}

impl OpenApiSpecLoader {
    pub fn new(
        base_path: impl Into<String>,
        default_environment: impl Into<String>,
        configured_servers: Vec<Value>,
    ) -> Self {
        OpenApiSpecLoader {
            base_path: base_path.into(),
            default_environment: default_environment.into(),
            configured_servers,
            client: reqwest::Client::builder()
                .timeout(OPENAPI_REQUEST_TIMEOUT)
                .redirect(reqwest::redirect::Policy::limited(5))
                .build()
                .expect("failed to build HTTP client"),
        }
    }

    pub async fn load_file(&self, source_path: &Path) -> Result<Value> {
        let absolute = source_path
            .canonicalize()
            .unwrap_or_else(|_| source_path.to_path_buf());
        if !absolute.exists() {
            bail!(
                "OpenAPI specification does not exist: {}",
                absolute.display()
            );
        }
        let length = std::fs::metadata(&absolute)?.len() as usize;
        if length > MAX_OPENAPI_BYTES {
            bail!(
                "OpenAPI specification exceeds the {} MB limit",
                MAX_OPENAPI_BYTES / (1024 * 1024)
            );
        }
        let bytes =
            std::fs::read(&absolute).with_context(|| format!("reading {}", absolute.display()))?;
        self.parse(&bytes, &absolute.to_string_lossy())
    }

    pub async fn load_url(&self, uri: &str, headers: &HashMap<String, String>) -> Result<Value> {
        let url: reqwest::Url = uri.parse().with_context(|| format!("invalid URL: {uri}"))?;
        if url.scheme() != "http" && url.scheme() != "https" {
            bail!("--spec-url only supports http:// and https:// URLs");
        }
        if !url.username().is_empty() || url.password().is_some() {
            bail!("Credentials are not allowed in --spec-url; use --spec-header-env");
        }

        let mut request = self.client.get(url.clone());
        for (name, value) in headers {
            request = request.header(name, value);
        }
        if !headers
            .keys()
            .any(|name| name.eq_ignore_ascii_case("accept"))
        {
            request = request.header("Accept", "application/json, application/yaml, text/yaml");
        }

        let response = request
            .send()
            .await
            .with_context(|| format!("downloading {uri}"))?;
        if !response.status().is_success() {
            bail!(
                "Unable to download OpenAPI specification: HTTP {}",
                response.status()
            );
        }
        let bytes = read_limited_response(response, MAX_OPENAPI_BYTES).await?;
        self.parse(&bytes, uri)
    }

    pub fn parse(&self, bytes: &[u8], source: &str) -> Result<Value> {
        if bytes.is_empty() {
            bail!("OpenAPI specification is empty");
        }
        if bytes.len() > MAX_OPENAPI_BYTES {
            bail!(
                "OpenAPI specification exceeds the {} MB limit",
                MAX_OPENAPI_BYTES / (1024 * 1024)
            );
        }

        let text = std::str::from_utf8(bytes).map_err(|_| anyhow!("OpenAPI is not valid UTF-8"))?;
        let decoded: Value = serde_json::from_str(text)
            .or_else(|_| serde_yaml::from_str(text).context("unable to parse OpenAPI JSON or YAML"))
            .map_err(|_| anyhow!("Unable to parse OpenAPI JSON or YAML: {source}"))?;

        if !decoded.is_object() {
            bail!("OpenAPI root must be an object");
        }

        self.validate(&decoded, source)?;
        Ok(self.prepare_for_froggy_docs(decoded))
    }

    pub fn validate(&self, spec: &Value, source: &str) -> Result<()> {
        if spec.get("swagger").is_some() {
            bail!("Swagger 2.0 is not supported yet. Convert this document to OpenAPI 3.0 or 3.1.");
        }

        let version = spec.get("openapi").and_then(Value::as_str).unwrap_or("");
        if !valid_openapi_version(version) {
            bail!("Unsupported or missing openapi version. Expected OpenAPI 3.0.x or 3.1.x.");
        }

        let info = spec
            .get("info")
            .and_then(Value::as_object)
            .ok_or_else(|| anyhow!("info.title must be a non-empty string"))?;
        let title = info.get("title").and_then(Value::as_str).unwrap_or("");
        if title.trim().is_empty() {
            bail!("info.title must be a non-empty string");
        }
        let version = info.get("version").and_then(Value::as_str).unwrap_or("");
        if version.trim().is_empty() {
            bail!("info.version must be a non-empty string");
        }

        let paths = spec
            .get("paths")
            .and_then(Value::as_object)
            .ok_or_else(|| anyhow!("paths must be an object"))?;
        const OPERATIONS: [&str; 8] = [
            "get", "post", "put", "patch", "delete", "options", "head", "trace",
        ];
        for (path_name, path_item) in paths {
            if !path_name.starts_with('/') {
                bail!("paths.{path_name} must start with /");
            }
            let path_item = path_item
                .as_object()
                .ok_or_else(|| anyhow!("paths.{path_name} must be an object"))?;
            for (operation, value) in path_item {
                let method = operation.to_ascii_lowercase();
                if OPERATIONS.contains(&method.as_str()) && !value.is_object() {
                    bail!("paths.{path_name}.{method} must be an object");
                }
            }
        }

        self.validate_references(spec, spec, source, "$")
    }

    pub fn write(&self, spec: &Value, output_path: &Path) -> Result<bool> {
        let file = output_path
            .canonicalize()
            .unwrap_or_else(|_| output_path.to_path_buf());
        let encoded = format!("{}\n", serde_json::to_string_pretty(spec)?);
        if file.exists() && std::fs::read_to_string(&file)? == encoded {
            return Ok(false);
        }

        if let Some(parent) = file.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let temporary = format!("{}.{}.tmp", file.display(), std::process::id());
        std::fs::write(&temporary, &encoded)?;
        #[cfg(windows)]
        if file.exists() {
            std::fs::remove_file(&file)?;
        }
        std::fs::rename(&temporary, &file)?;
        let _ = std::fs::remove_file(&temporary);
        Ok(true)
    }

    fn prepare_for_froggy_docs(&self, input: Value) -> Value {
        let mut spec = resolve_references(input.clone(), input, &mut HashSet::new());
        self.normalize_operations(&mut spec);

        if !self.configured_servers.is_empty() {
            spec["servers"] = Value::Array(self.configured_servers.clone());
        }

        let mut extension = spec
            .get("x-froggy-docs")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        extension.insert(
            "basePath".to_string(),
            Value::String(self.base_path.clone()),
        );
        if !self.default_environment.is_empty() {
            extension.insert(
                "defaultEnvironment".to_string(),
                Value::String(self.default_environment.clone()),
            );
        }
        spec["x-froggy-docs"] = Value::Object(extension);
        spec
    }

    fn normalize_operations(&self, spec: &mut Value) {
        const METHODS: [&str; 8] = [
            "get", "post", "put", "patch", "delete", "options", "head", "trace",
        ];
        let global_security = spec.get("security").cloned();
        let Some(paths) = spec.get_mut("paths").and_then(Value::as_object_mut) else {
            return;
        };

        let path_keys: Vec<String> = paths.keys().cloned().collect();
        for path_key in path_keys {
            let Some(path_item) = paths.get_mut(&path_key).and_then(Value::as_object_mut) else {
                continue;
            };
            let path_parameters = path_item
                .get("parameters")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();

            let method_keys: Vec<String> = path_item.keys().cloned().collect();
            let mut normalized_path = Map::new();
            for key in method_keys {
                let method = key.to_ascii_lowercase();
                if !METHODS.contains(&method.as_str()) {
                    continue;
                }
                let Some(operation_value) = path_item.get(&key) else {
                    continue;
                };
                if !operation_value.is_object() {
                    continue;
                }
                let mut operation = operation_value.clone();

                if !path_parameters.is_empty() {
                    let operation_parameters = operation
                        .get("parameters")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    operation["parameters"] =
                        Value::Array(merge_parameters(&path_parameters, &operation_parameters));
                }
                if operation.get("security").is_none() && global_security.is_some() {
                    operation["security"] = global_security.clone().unwrap();
                }
                if let Some(request_body) = operation.get_mut("requestBody") {
                    normalize_json_content(request_body);
                }
                if let Some(responses) = operation
                    .get_mut("responses")
                    .and_then(Value::as_object_mut)
                {
                    for response in responses.values_mut() {
                        normalize_json_content(response);
                    }
                }
                normalized_path.insert(method, operation);
            }
            *path_item = normalized_path;
        }
    }

    fn validate_references(
        &self,
        value: &Value,
        root: &Value,
        _source: &str,
        location: &str,
    ) -> Result<()> {
        match value {
            Value::Array(items) => {
                for (index, item) in items.iter().enumerate() {
                    self.validate_references(item, root, _source, &format!("{location}[{index}]"))?;
                }
            }
            Value::Object(map) => {
                if let Some(reference) = map.get("$ref").and_then(Value::as_str) {
                    if !reference.starts_with("#/") {
                        bail!("External reference at {location} is not supported yet: {reference}");
                    }
                    if resolve_pointer(root, reference).is_none() {
                        bail!("Unresolved reference at {location}: {reference}");
                    }
                }
                for (key, item) in map {
                    self.validate_references(item, root, _source, &format!("{location}.{key}"))?;
                }
            }
            _ => {}
        }
        Ok(())
    }
}

fn merge_parameters(inherited: &[Value], operation: &[Value]) -> Vec<Value> {
    let mut merged: HashMap<String, Value> = HashMap::new();
    for parameter in inherited.iter().chain(operation.iter()) {
        if !parameter.is_object() {
            continue;
        }
        let name = parameter.get("name").and_then(Value::as_str).unwrap_or("");
        let location = parameter.get("in").and_then(Value::as_str).unwrap_or("");
        merged.insert(format!("{location}\0{name}"), parameter.clone());
    }
    merged.into_values().collect()
}

fn normalize_json_content(container: &mut Value) {
    let Some(content) = container.get_mut("content").and_then(Value::as_object_mut) else {
        return;
    };
    if !content.contains_key("application/json") {
        let compatible = content.iter().find(|(key, _)| {
            let media_type = key.to_ascii_lowercase();
            media_type.ends_with("+json") || media_type.contains("/json")
        });
        if let Some((_, value)) = compatible {
            content.insert("application/json".to_string(), value.clone());
        }
    }

    for media_type in content.values_mut().filter(|value| value.is_object()) {
        if media_type.get("example").is_some()
            || media_type
                .get("examples")
                .and_then(Value::as_object)
                .is_none()
        {
            continue;
        }
        let Some(examples) = media_type.get("examples").and_then(Value::as_object) else {
            continue;
        };
        if examples.is_empty() {
            continue;
        }
        if let Some(Value::Object(first)) = examples.values().next() {
            if let Some(value) = first.get("value") {
                media_type["example"] = value.clone();
            }
        }
    }
}

fn resolve_references(document: Value, root: Value, stack: &mut HashSet<String>) -> Value {
    resolve_value(document, &root, stack)
}

fn resolve_value(value: Value, root: &Value, stack: &mut HashSet<String>) -> Value {
    match value {
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|item| resolve_value(item, root, stack))
                .collect(),
        ),
        Value::Object(mut map) => {
            if let Some(reference) = map.get("$ref").and_then(Value::as_str).map(str::to_string) {
                if reference.starts_with("#/") && !stack.contains(&reference) {
                    if let Some(target) = resolve_pointer(root, &reference).cloned() {
                        if target.is_object() {
                            stack.insert(reference.clone());
                            let resolved = resolve_value(target, root, stack);
                            stack.remove(&reference);
                            map.remove("$ref");
                            if let Value::Object(mut resolved_map) = resolved {
                                for (key, item) in map {
                                    resolved_map.insert(key, resolve_value(item, root, stack));
                                }
                                return Value::Object(resolved_map);
                            }
                        }
                    }
                }
            }
            let mut new_map = Map::new();
            for (key, item) in map {
                new_map.insert(key, resolve_value(item, root, stack));
            }
            Value::Object(new_map)
        }
        other => other,
    }
}

fn resolve_pointer<'a>(root: &'a Value, reference: &str) -> Option<&'a Value> {
    let mut current = root;
    let body = reference.strip_prefix("#/").unwrap_or(reference);
    for raw_segment in body.split('/') {
        let segment = raw_segment.replace("~1", "/").replace("~0", "~");
        current = current.get(&segment)?;
    }
    Some(current)
}

fn valid_openapi_version(version: &str) -> bool {
    let rest = match version.strip_prefix("3.") {
        Some(rest) => rest,
        None => return false,
    };
    let rest = match rest.strip_prefix('0') {
        Some(rest) => rest,
        None => match rest.strip_prefix('1') {
            Some(rest) => rest,
            None => return false,
        },
    };
    let after = match rest.strip_prefix('.') {
        Some(after) => after,
        None => return false,
    };
    let digit_count = after.chars().take_while(|c| c.is_ascii_digit()).count();
    if digit_count == 0 {
        return false;
    }
    let remainder = &after[digit_count..];
    remainder.is_empty() || remainder.starts_with('.') || remainder.starts_with('-')
}

async fn read_limited_response(response: reqwest::Response, limit: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.context("reading remote OpenAPI specification")?;
        if bytes.len() + chunk.len() > limit {
            bail!("Remote OpenAPI specification exceeds the 10 MB limit");
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn loader() -> OpenApiSpecLoader {
        OpenApiSpecLoader::new("/", "", vec![])
    }

    fn parse_json(loader: &OpenApiSpecLoader, value: Value) -> Value {
        let bytes = serde_json::to_vec(&value).unwrap();
        loader.parse(&bytes, "openapi.json").unwrap()
    }

    #[test]
    fn loads_yaml_and_adds_runtime_config() {
        let loader = OpenApiSpecLoader::new("/docs/api/", "Staging", vec![]);
        let spec = loader
            .parse(
                br#"
openapi: 3.1.0
info:
  title: Imported API
  version: 2.0.0
paths:
  /users:
    get:
      responses:
        "200":
          description: Success
"#,
                "openapi.yaml",
            )
            .unwrap();

        assert_eq!(spec["openapi"], "3.1.0");
        assert!(spec["paths"]["/users"].is_object());
        assert_eq!(spec["x-froggy-docs"]["basePath"], "/docs/api/");
        assert_eq!(spec["x-froggy-docs"]["defaultEnvironment"], "Staging");
    }

    #[test]
    fn resolves_internal_component_references() {
        let loader = loader();
        let spec = parse_json(
            &loader,
            serde_json::json!({
                "openapi": "3.0.3",
                "info": {"title": "Reference API", "version": "1.0.0"},
                "paths": {
                    "/users": {
                        "post": {
                            "requestBody": {
                                "content": {
                                    "application/json": {
                                        "schema": {"$ref": "#/components/schemas/User"}
                                    }
                                }
                            },
                            "responses": {"200": {"description": "Success"}}
                        }
                    }
                },
                "components": {
                    "schemas": {
                        "User": {
                            "type": "object",
                            "properties": {"name": {"type": "string"}}
                        }
                    }
                }
            }),
        );

        let schema = &spec["paths"]["/users"]["post"]["requestBody"]["content"]["application/json"]
            ["schema"];
        assert_eq!(schema["type"], "object");
        assert_eq!(schema["properties"]["name"]["type"], "string");
    }

    #[test]
    fn normalizes_path_params_and_inherited_security() {
        let loader = loader();
        let spec = parse_json(
            &loader,
            serde_json::json!({
                "openapi": "3.0.3",
                "info": {"title": "Normalized API", "version": "1.0.0"},
                "security": [{"bearerAuth": []}],
                "paths": {
                    "/users/{id}": {
                        "summary": "User operations",
                        "parameters": [
                            {"name": "id", "in": "path", "required": true, "schema": {"type": "string"}}
                        ],
                        "get": {
                            "parameters": [
                                {"name": "expand", "in": "query", "schema": {"type": "boolean"}}
                            ],
                            "responses": {
                                "200": {
                                    "description": "Success",
                                    "content": {
                                        "application/problem+json": {
                                            "examples": {
                                                "default": {"value": {"id": "123"}}
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }),
        );

        let path_item = &spec["paths"]["/users/{id}"];
        assert_eq!(path_item.as_object().unwrap().len(), 1);
        assert!(path_item["get"].is_object());
        assert_eq!(path_item["get"]["parameters"].as_array().unwrap().len(), 2);
        assert!(path_item["get"]["security"].is_array());
        assert_eq!(
            path_item["get"]["responses"]["200"]["content"]["application/json"]["example"]["id"],
            "123"
        );
    }

    #[test]
    fn rejects_swagger_2_and_unresolved_references() {
        let loader = loader();

        let swagger = serde_json::to_vec(&serde_json::json!({
            "swagger": "2.0",
            "info": {"title": "Legacy", "version": "1.0.0"},
            "paths": {}
        }))
        .unwrap();
        assert!(loader.parse(&swagger, "swagger.json").is_err());

        let broken = serde_json::to_vec(&serde_json::json!({
            "openapi": "3.0.3",
            "info": {"title": "Broken", "version": "1.0.0"},
            "paths": {},
            "components": {"schemas": {"Broken": {"$ref": "#/components/schemas/Missing"}}}
        }))
        .unwrap();
        assert!(loader.parse(&broken, "broken.json").is_err());
    }

    #[tokio::test]
    async fn downloads_a_protected_remote_specification() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let body =
            r#"{"openapi":"3.0.3","info":{"title":"Remote API","version":"1.0.0"},"paths":{}}"#;

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 8192];
            let n = socket.read(&mut buf).await.unwrap();
            let request = String::from_utf8_lossy(&buf[..n]).to_string();
            let authorization = request
                .lines()
                .find(|line| line.to_ascii_lowercase().starts_with("authorization:"))
                .map(|line| {
                    line.split_once(':')
                        .map(|(_, v)| v.trim().to_string())
                        .unwrap_or_default()
                })
                .unwrap_or_default();
            let _ = tx.send(authorization);

            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        });

        let loader = OpenApiSpecLoader::new("/", "", vec![]);
        let mut headers = HashMap::new();
        headers.insert("Authorization".to_string(), "Bearer test-token".to_string());
        let spec = loader
            .load_url(&format!("http://127.0.0.1:{port}/openapi.json"), &headers)
            .await
            .unwrap();

        assert_eq!(spec["info"]["title"], "Remote API");
        assert_eq!(rx.recv().await.unwrap(), "Bearer test-token");
    }
}
