# syntax=docker/dockerfile:1
# Build: a static, size-optimised musl binary (see [profile.release] in Cargo.toml).
FROM rust:1.100.1-alpine3.25@sha256:1906bb6dd3d6de828a5b0707f06fb35c1f1de4e79c3bceb0193df54e7caa6d32 AS builder
RUN apk add --no-cache build-base ca-certificates
WORKDIR /build
ENV CARGO_BUILD_JOBS=2
# The image already contains the pinned toolchain; rustfmt/clippy aren't needed here.
ENV RUSTUP_TOOLCHAIN=1.100.1
COPY Cargo.toml Cargo.lock ./
COPY migrations migrations
COPY src src
COPY web web
COPY docs/assets/accept-payments.svg docs/assets/
COPY contracts/deposit.creation.hex contracts/factory.runtime.hex contracts/
RUN --mount=type=cache,id=payroof-registry,target=/usr/local/cargo/registry \
    --mount=type=cache,id=payroof-musl,target=/build/target \
    cargo build --locked --release \
    && mkdir -p /out/data /out/tmp && chmod 1777 /out/tmp \
    && cp target/release/payroof /out/payroof \
    && ! readelf -l /out/payroof | grep -q INTERP

# Runtime: nothing but the binary, CA certificates and two writable directories.
FROM scratch
COPY --from=builder /etc/ssl/certs/ca-certificates.crt /etc/ssl/certs/ca-certificates.crt
COPY --from=builder /out/payroof /usr/local/bin/payroof
COPY --from=builder --chown=10001:10001 /out/data /data
COPY --from=builder /out/tmp /tmp
ENV SSL_CERT_FILE=/etc/ssl/certs/ca-certificates.crt
USER 10001:10001
WORKDIR /data
EXPOSE 8080
STOPSIGNAL SIGTERM
HEALTHCHECK --interval=10s --timeout=3s --start-period=30s --retries=6 \
    CMD ["/usr/local/bin/payroof", "healthcheck", "http://127.0.0.1:8080/readyz"]
ENTRYPOINT ["/usr/local/bin/payroof"]
CMD ["/etc/payroof/payroof.toml"]
