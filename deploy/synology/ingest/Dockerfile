# Ingest: the only container that holds source credentials and writes /kb.
# It never runs a model; nothing it fetches is interpreted here.
FROM rust:1.91-slim-bookworm AS build
RUN apt-get update && apt-get install -y --no-install-recommends pkg-config libssl-dev protobuf-compiler && rm -rf /var/lib/apt/lists/*
WORKDIR /app
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
RUN cargo build --locked --release -p kb-cli

FROM debian:bookworm-slim
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates git python3 python3-venv \
 && rm -rf /var/lib/apt/lists/*
# MarkItDown converts Originals for the `files` source (`[files] markitdown`).
# The extras pull in its PDF and Office converters; bare `markitdown` lacks them.
RUN python3 -m venv /opt/markitdown \
 && /opt/markitdown/bin/pip install --no-cache-dir 'markitdown[pdf,docx,xlsx,pptx]' \
 && ln -s /opt/markitdown/bin/markitdown /usr/local/bin/markitdown
COPY --from=build /app/target/release/kb /usr/local/bin/kb
COPY deploy/synology/ingest/ingest.sh /usr/local/bin/pasta-ingest
RUN useradd --uid 10001 --create-home ingest
# Source CLIs (gog, slack-api, linear-api, glab) are operator-supplied: mount
# them at /opt/pasta-tools/bin. Their credentials go in the ingest-only
# credentials mount, never in the assistant or wiki containers.
ENV PATH=/opt/pasta-tools/bin:$PATH \
    PASTA_CONFIG=/config/pasta.toml
USER 10001:10001
ENTRYPOINT ["pasta-ingest"]
CMD ["sync"]
