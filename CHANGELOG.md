## 1.3.0

- Rewrote the CLI and backend in Rust (single self-contained binary with embedded web assets).
- Replaced the Dart HTTP server with axum and the file watcher with notify.
- Added a `--host` option so the docs server can bind to `0.0.0.0` in containers.
- Added typed configuration parsing and stricter static analysis (clippy).
- Promoted the npm package to a stable release.

## 1.3.0-beta.1

- Added local OpenAPI 3.0/3.1 JSON and YAML input with `--spec`.
- Added remote OpenAPI input, protected headers, and live polling with `--spec-url`.
- Added structural validation, internal `$ref` expansion, size and timeout limits, and last-valid reload behavior.
- Expanded the development proxy to support API paths without an `/api` prefix.

## 1.2.0-beta.2

- Fixed npm-installed `serve` using the packaged sample specification instead of the generated project specification.

## 1.2.0-beta.1

- Added production-ready static builds with configurable base paths and API environments.
- Added an npm launcher with versioned binary caching and SHA-256 verification.
- Added Linux, macOS, and Windows release artifacts with automated npm publishing.
- Added deployment safeguards, package tests, and beta release documentation.

## 1.0.0

- Initial version.
