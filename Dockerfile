# syntax=docker/dockerfile:1

# ---- build stage ----
FROM rust:1-bookworm AS build
WORKDIR /app

COPY Cargo.toml Cargo.lock ./
RUN mkdir src && echo 'fn main() {}' > src/main.rs \
 && cargo build --release --locked

COPY src ./src
COPY public ./public
RUN touch src/main.rs && cargo build --release --locked

# ---- runtime stage ----
FROM gcr.io/distroless/cc-debian12:nonroot
COPY --from=build /app/target/release/watchparty /usr/local/bin/watchparty

ENV BIND_ADDR=0.0.0.0:3000 \
    VIDEO_PATH=/media/film.mp4 \
    RUST_LOG=info
EXPOSE 3000
USER nonroot

HEALTHCHECK --interval=30s --timeout=3s --start-period=5s --retries=3 \
  CMD ["/usr/local/bin/watchparty", "healthcheck"]

ENTRYPOINT ["/usr/local/bin/watchparty"]
