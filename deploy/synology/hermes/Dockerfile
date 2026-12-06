# Operator must supply a tested upstream image pinned by digest.
ARG HERMES_IMAGE
FROM rust:1.91-slim-bookworm AS build
RUN apt-get update && apt-get install -y --no-install-recommends pkg-config libssl-dev protobuf-compiler && rm -rf /var/lib/apt/lists/*
WORKDIR /app
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
RUN cargo build --locked --release -p pasta-assistant -p kb-cli -p kb-mcp

FROM ${HERMES_IMAGE}
COPY --from=build /app/target/release/pasta-assistant /app/target/release/kb /app/target/release/kb-mcp /usr/local/bin/
# MarkItDown converts Originals for the `files` source (`[files] markitdown`).
# The extras pull in its PDF and Office converters; bare `markitdown` lacks them.
# Needs python3 with venv support in the upstream image; unverified here.
RUN python3 -m venv /opt/markitdown \
 && /opt/markitdown/bin/pip install --no-cache-dir 'markitdown[pdf,docx,xlsx,pptx]' \
 && ln -s /opt/markitdown/bin/markitdown /usr/local/bin/markitdown
# Keep upstream /init entrypoint and its privilege drop.
