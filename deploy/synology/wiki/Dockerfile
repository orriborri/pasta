# Wiki upkeep: one bounded headless agent pass (llm-wiki/run-upkeep.sh).
# It reads untrusted evidence with a model, so it gets no source credentials,
# read-only indexes, and write access to nothing but <vault>/.llm-wiki.
FROM rust:1.91-slim-bookworm AS build
RUN apt-get update && apt-get install -y --no-install-recommends pkg-config libssl-dev protobuf-compiler && rm -rf /var/lib/apt/lists/*
WORKDIR /app
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
RUN cargo build --locked --release -p kb-cli -p kb-mcp

FROM node:22-bookworm-slim
# Pin the agent CLI; upgrade deliberately, like the Hermes image digest.
ARG CLAUDE_CODE_VERSION
RUN test -n "$CLAUDE_CODE_VERSION" || { echo "set CLAUDE_CODE_VERSION"; exit 1; }
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates python3 \
 && rm -rf /var/lib/apt/lists/* \
 && npm install -g --omit=dev "@anthropic-ai/claude-code@${CLAUDE_CODE_VERSION}" \
 && npm cache clean --force
COPY --from=build /app/target/release/kb /app/target/release/kb-mcp /usr/local/bin/
COPY llm-wiki /opt/pasta/llm-wiki
COPY deploy/synology/wiki/mcp.json /opt/pasta/wiki-mcp.json
RUN useradd --uid 10001 --create-home wiki
ENV HOME=/state \
    XDG_STATE_HOME=/state \
    PASTA_CONFIG=/config/pasta.toml \
    PASTA_VAULT_PATH=/vault \
    WIKI_MCP_CONFIG=/opt/pasta/wiki-mcp.json
USER 10001:10001
WORKDIR /state
ENTRYPOINT ["/opt/pasta/llm-wiki/run-upkeep.sh"]
