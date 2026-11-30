FROM rust:1.98.1-bookworm AS builder

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        build-essential \
        clang \
        cmake \
        libclang-dev \
        libssl-dev \
        pkg-config \
        protobuf-compiler \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /src

COPY Cargo.toml Cargo.lock rust-toolchain.toml README.md ./
COPY src ./src
COPY bin ./bin

RUN cargo build --release --locked --bins

FROM debian:bookworm-slim

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        ca-certificates \
        libssl3 \
        sqlite3 \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --system --gid 10001 zatboard \
    && useradd --system --uid 10001 --gid zatboard --home-dir /var/lib/zatboard --shell /usr/sbin/nologin zatboard \
    && install -d -o zatboard -g zatboard -m 0700 /var/lib/zatboard /etc/zatboard

COPY --from=builder /src/target/release/zatboard /usr/local/bin/zatboard
COPY --from=builder /src/target/release/zatboard-coordinator /usr/local/bin/zatboard-coordinator
COPY --chown=root:root --chmod=0644 coordinator.conf.example /etc/zatboard/coordinator.conf.example

USER zatboard

WORKDIR /var/lib/zatboard

VOLUME ["/var/lib/zatboard"]

ENTRYPOINT ["zatboard-coordinator"]
CMD ["poll", "--config", "/etc/zatboard/coordinator.conf"]
