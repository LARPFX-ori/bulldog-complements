# Reproducible Linux Docker image for validating Bulldog Complements OpenFX 1.4
# bundles against the real Neoveg host (`https://github.com/LARPFX-ori/neoveg.git`).
#
# Build:
#   docker build -f docker/neoveg-ofx.Dockerfile -t bulldog-neoveg-ofx docker
#
# Run via helper script:
#   python3 scripts/test-neoveg-ofx.py --docker

FROM ubuntu:24.04

ARG DEBIAN_FRONTEND=noninteractive
ARG NEOVEG_REPO=https://github.com/LARPFX-ori/neoveg.git
ARG NEOVEG_REF=main

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        build-essential ca-certificates curl git pkg-config \
        libasound2-dev libwayland-dev libxkbcommon-dev xvfb xauth \
        python3 \
    && rm -rf /var/lib/apt/lists/*

ENV RUSTUP_HOME=/usr/local/rustup \
    CARGO_HOME=/usr/local/cargo \
    PATH=/usr/local/cargo/bin:$PATH \
    CARGO_TERM_COLOR=always \
    CARGO_INCREMENTAL=0

RUN curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs \
        | sh -s -- -y --no-modify-path --profile minimal \
            --default-toolchain stable \
    && rustc --version && cargo --version

# Clone and build the Neoveg binary once into /opt/neoveg/bin/neoveg
RUN git clone --depth 1 --branch "${NEOVEG_REF}" "${NEOVEG_REPO}" /opt/neoveg-src \
    && cd /opt/neoveg-src \
    && cargo build -p neoveg --release -j 2 \
    && mkdir -p /opt/neoveg/bin \
    && cp target/release/neoveg /opt/neoveg/bin/neoveg \
    && rm -rf /opt/neoveg-src/target

ENV NEOVEG_BIN=/opt/neoveg/bin/neoveg
WORKDIR /src
