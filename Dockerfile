# syntax=docker/dockerfile:1
FROM rust:1.101.0-slim-bookworm AS build
RUN apt-get update && apt-get install -y --no-install-recommends build-essential \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /build
COPY Cargo.toml Cargo.lock build.rs ./
COPY src ./src
ARG BUILD_JOBS=2
RUN cargo build --release --locked --features server --bin tasks-server --jobs "$BUILD_JOBS"

FROM debian:bookworm-slim AS runtime
RUN groupadd --gid 10001 tasks && useradd --uid 10001 --gid 10001 --no-create-home tasks
COPY --from=build /build/target/release/tasks-server /usr/local/bin/tasks-server
USER 10001:10001
# Cap Linux glibc per-thread malloc arenas so blocking workers do not retain
# fragmented heap arenas after large uploads or responses.
ENV MALLOC_ARENA_MAX=2
EXPOSE 8080
STOPSIGNAL SIGTERM
ENTRYPOINT ["tasks-server"]
CMD ["serve", "--listen", "0.0.0.0:8080"]
