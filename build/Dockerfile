# The image builder: compiles the agentboot CLI and the live tools for Linux,
# then an Ubuntu 24.04 amd64 stage with the tools `agentboot build --native`
# runs. Images pinned by digest; Dependabot raises a PR when either moves.
FROM rust:1.100.0-bookworm@sha256:75d26c23c24cc6ea1cdabf0714a6bff8fd7bf3248716043fd7ae86dac7f41b94 AS rust
WORKDIR /build
COPY Cargo.toml Cargo.lock rust-toolchain.toml ./
COPY crates crates
# Built on Debian 12 (glibc 2.36), so the binaries also run on Ubuntu 24.04 (2.39).
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/build/target \
    cargo build --release --locked -p agentboot -p agentboot-live \
 && cp target/release/agentboot target/release/ab-live /

FROM ubuntu:25.10@sha256:7cc5e35f6567ee8c66d2abb4aab0fd866669e6207c237c3a8f0947a5c7f17092
RUN sed -i 's/^Components: main$/Components: main universe/' /etc/apt/sources.list.d/ubuntu.sources \
 && apt-get update \
 && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
      squashfs-tools xorriso mtools dosfstools librsvg2-bin ca-certificates zstd fonts-jetbrains-mono fonts-inter fontconfig \
 && rm -rf /var/lib/apt/lists/*
COPY --from=rust /agentboot /usr/local/bin/agentboot
COPY --from=rust /ab-live /usr/local/lib/agentboot/ab-live
