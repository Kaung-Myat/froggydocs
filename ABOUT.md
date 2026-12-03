# 🐸 FroggyDocs Project Guide

## Overview

FroggyDocs is a cross-platform tool designed to auto-generate interactive API documentation from code annotations. It supports multiple programming languages (JavaScript, Python, Go, Ruby, and others) and provides a modern web interface for viewing and testing API endpoints.

### Core Technologies

- **Language:** Rust
- **Frontend:** Static web assets (`frontend/web/`) embedded into the binary
- **HTTP Server:** [axum](https://github.com/tokio-rs/axum)
- **CLI / Watching:** `clap`, `notify`
- **Specification:** OpenAPI 3.0.0 / 3.1

### Architecture

- **CLI (`src/main.rs`, `src/cli.rs`):** The entry point for commands like `serve` and `watch`.
- **Parser (`src/parser.rs`):** Scans source files for comments starting with `@api` and other tags to build the OpenAPI specification.
- **Web Server (`src/server.rs`):** Serves the generated documentation and handles API proxying for the "Try It Out" feature.
- **Frontend (`frontend/web/`):** Static assets that consume the generated `froggy_docs.json` and render the UI.

---

## Getting Started

### Prerequisites

- Rust toolchain installed and configured.
- (Optional) Node.js/npm for global installation.
- (Optional) Docker for containerized deployment.

### Development Setup

1.  **Build the project:**

    ```bash
    cargo build
    ```

2.  **Run the CLI locally:**

    ```bash
    cargo run -- serve
    ```

### Testing

```bash
cargo test
npm test
```

---

## Development Conventions

### Annotation Syntax

The parser scans for specific tags in comments. Supported languages use their standard comment prefixes (e.g., `//` for JS/Dart, `#` for Python).

| Tag | Description | Example |
|-----|-------------|---------|
| `@api` | Defines the method and path | `@api POST /api/users` |
| `@desc` | Brief description of the endpoint | `@desc Create a new user` |
| `@tag` | Groups endpoints in the UI | `@tag Users` |
| `@body` | Defines a request body field | `@body name string User's full name` |
| `@body-json` | Inline JSON schema for the body | `@body-json {"id": 1}` |
| `@auth` | Marks the endpoint as requiring authentication | `@auth` |

### Coding Standards

- Run `cargo fmt` and `cargo clippy --all-targets --all-features -- -D warnings` before opening changes.
- Ensure all new logic is added to `src/` and its module is declared in `main.rs`.
- Frontend assets are static files located in `frontend/web/`.

---

## Deployment and Distribution

### npm

The project includes a `package.json` for distribution via npm. The npm package is a small Node.js launcher that downloads and verifies the matching native Rust binary from GitHub Releases.

### Docker

A `Dockerfile` is provided for containerization.

```bash
docker build -t froggy-docs .
docker run -p 8080:8080 froggy-docs
```

---

## Key Files

- `src/main.rs`: CLI entry point.
- `src/parser.rs`: Core logic for parsing annotations and generating OpenAPI JSON.
- `src/server.rs`: axum-based server with proxy support.
- `frontend/web/`: Static documentation UI assets.
- `frontend/web/froggy_docs.json`: The fallback OpenAPI specification embedded into the binary.
