# syntax=docker/dockerfile:1.7
FROM rust:1.98.0-bookworm AS source

ARG SKY_BACKCRAFT_BUILD_REVISION=""
ARG SKY_BACKCRAFT_VERIFICATION_RECEIPT=""
ENV SKY_BACKCRAFT_BUILD_REVISION=${SKY_BACKCRAFT_BUILD_REVISION}
ENV SKY_BACKCRAFT_VERIFICATION_RECEIPT=${SKY_BACKCRAFT_VERIFICATION_RECEIPT}

WORKDIR /workspace
COPY Cargo.toml Cargo.lock rust-toolchain.toml clippy.toml ./
COPY .cargo .cargo
COPY crates crates
COPY xtask xtask

FROM source AS ci
COPY Makefile ./
COPY scripts scripts
COPY skill_backcraft skill_backcraft
RUN apt-get update \
    && apt-get install --yes --no-install-recommends python3 \
    && rm -rf /var/lib/apt/lists/* \
    && rustup component add --toolchain 1.98.0 rustfmt clippy \
    && command -v flock \
    && cargo fetch --locked
CMD ["sh", "scripts/shell/ci.sh"]

FROM source AS builder
RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,target=/usr/local/cargo/git,sharing=locked \
    cargo build --locked --release --package backcraft-cli

FROM debian:bookworm-slim AS runtime

RUN apt-get update \
    && apt-get install --yes --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 10001 spotlab \
    && useradd --uid 10001 --gid spotlab --no-create-home --shell /usr/sbin/nologin spotlab \
    && install --directory --owner spotlab --group spotlab /var/lib/spot-lab

COPY --from=builder /workspace/target/release/backcraft /usr/local/bin/backcraft
COPY --chmod=755 scripts/shell/container-entrypoint.sh /usr/local/bin/backcraft-entrypoint

USER 10001:10001
WORKDIR /var/lib/spot-lab
EXPOSE 8130
ENTRYPOINT ["/usr/local/bin/backcraft-entrypoint"]
