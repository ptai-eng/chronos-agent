FROM ubuntu:26.04

ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates curl git tar \
    && rm -rf /var/lib/apt/lists/*

ARG CHRONOS_VERSION=v1.10.0
LABEL org.opencontainers.image.source="https://github.com/ptai-eng/chronos-agent"
LABEL org.opencontainers.image.description="5D living code graph, AST symbol editing, refactoring & blast-radius gate in 1 Rust binary"
LABEL org.opencontainers.image.licenses="MIT"
LABEL io.modelcontextprotocol.server.name="io.github.ptai-eng/chronos-agent"
RUN set -eu \
    && curl -fsSL -o /tmp/chronos-linux-x64.tar.gz "https://github.com/ptai-eng/chronos-agent/releases/download/${CHRONOS_VERSION}/chronos-linux-x64.tar.gz" \
    && curl -fsSL -o /tmp/SHA256SUMS.txt "https://github.com/ptai-eng/chronos-agent/releases/download/${CHRONOS_VERSION}/SHA256SUMS.txt" \
    && expected="$(grep -E '^[0-9a-f]{64}  chronos-linux-x64\.tar\.gz$' /tmp/SHA256SUMS.txt)" \
    && test -n "$expected" \
    && (cd /tmp && printf '%s\n' "$expected" | sha256sum -c -) \
    && tar -xzf /tmp/chronos-linux-x64.tar.gz -C /usr/local/bin \
    && rm -f /tmp/chronos-linux-x64.tar.gz /tmp/SHA256SUMS.txt \
    && chmod +x /usr/local/bin/chronos /usr/local/bin/chronos-mcp

WORKDIR /workspace
ENTRYPOINT ["chronos-mcp"]
CMD ["--workspace", "/workspace", "--no-watch"]
