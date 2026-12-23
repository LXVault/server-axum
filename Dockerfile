# ---- Build ----
FROM rust:1.97-slim-trixie AS build
WORKDIR /app

# Compile the dependencies on their own first, against an empty program, so Docker
# reuses that layer until Cargo.toml or Cargo.lock changes. `--locked` builds
# exactly what Cargo.lock pins and fails if the two disagree.
COPY Cargo.toml Cargo.lock ./
RUN mkdir src && echo 'fn main() {}' > src/main.rs && cargo build --release --locked

# `touch` because cargo compares times, and the copied file can be older than the
# empty program it replaces.
COPY src ./src
COPY db ./db
RUN touch src/main.rs && cargo build --release --locked

# ---- Runtime ----
FROM debian:trixie-slim AS runtime
# To check OpenRouter's certificate. The database driver has its own list.
COPY --from=build /etc/ssl/certs/ca-certificates.crt /etc/ssl/certs/ca-certificates.crt
# The schema and every dependency are inside this one file.
COPY --from=build /app/target/release/mcp-rag-server /usr/local/bin/mcp-rag-server

ENV NODE_ENV=production
EXPOSE 4000
USER nobody
CMD ["mcp-rag-server"]
