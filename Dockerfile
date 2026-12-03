# FroggyDocs Dockerfile
# Multi-stage build for a smaller image.

# Stage 1: Build
FROM rust:1-bookworm AS builder

WORKDIR /app
COPY . .
RUN cargo build --release

# Stage 2: Runtime
FROM debian:bookworm-slim

# Install curl for the healthcheck.
RUN apt-get update && apt-get install -y --no-install-recommends \
    curl \
    ca-certificates \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /app

# Copy the self-contained binary (static web assets are embedded).
COPY --from=builder /app/target/release/froggy-docs /usr/local/bin/froggy-docs
RUN chmod +x /usr/local/bin/froggy-docs

EXPOSE 8080

HEALTHCHECK --interval=30s --timeout=3s --start-period=5s --retries=3 \
    CMD curl -f http://localhost:8080/ || exit 1

CMD ["froggy-docs", "serve", "--host", "0.0.0.0"]
