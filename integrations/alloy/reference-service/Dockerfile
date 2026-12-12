# syntax=docker/dockerfile:1
# Ferrum Bastion reference service (Ferrum Alloy v1.0.0). Build context: this directory.
#   docker build -t reference-service:0.1.0 integrations/alloy/reference-service
#
# Every base image is pinned by digest:
#   - builder: the exact Rust image Ferrum Alloy v1.0.0 builds its own end-to-end image with
#     (ferrum-alloy@v1.0.0 examples/edge-observability/Dockerfile:11; toolchain 1.98.1 per
#     rust-toolchain.toml and docs/compatibility.json);
#   - runtime: the distroless cc nonroot base Ferrum Edge v1.0.1 ships on
#     (ferrum-edge@v1.0.1 Dockerfile.release:16). It has glibc 2.40, newer than the builder's
#     bookworm glibc 2.36, so the binary runs unchanged; no shell, no package manager.
# No secret is baked in: the management token, TLS material and alloy.toml are mounted at run time.

FROM rust:1.98.1-bookworm@sha256:93ce27a88655056a51dbdd8f5f2d7ddc071c7b0070fb288a37b5a285fc83971e AS build
WORKDIR /src
# rust-toolchain.toml is deliberately not copied: the image already is toolchain 1.98.1, and the
# file's component list would make rustup download components during the build.
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/usr/local/cargo/git \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked \
 && install -D -m 0755 target/release/reference-service /out/reference-service

FROM gcr.io/distroless/cc-debian13:nonroot@sha256:29ee70762214fe8190cea04ef1c0a84a8365879e047ce8f911ae5a5ab2355fa2
COPY --from=build /out/reference-service /usr/local/bin/reference-service
# Alloy binds 127.0.0.1:8080 by default; a container must bind a non-loopback address explicitly
# (ferrum-alloy@v1.0.0 docs/getting-started.md, docs/configuration.md:162). The management
# listener stays on its 127.0.0.1:9090 default unless FERRUM_ALLOY_MANAGEMENT_BIND (or alloy.toml)
# moves it, which Alloy only allows together with a management token.
ENV FERRUM_ALLOY_BIND=0.0.0.0:8080
USER 65532:65532
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/reference-service"]
# checkov:skip=CKV_DOCKER_2: Distroless image without a shell or HTTP client; Kubernetes probes and the Compose healthcheck use /livez and /readyz.
