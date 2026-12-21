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
