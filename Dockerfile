FROM rust:bookworm AS builder
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
RUN cargo build --release -p taskpacifist-server -p taskpacifist-cli

FROM debian:bookworm-slim
RUN useradd --system --create-home --home-dir /var/lib/taskpacifist taskpacifist \
    && mkdir -p /data \
    && chown -R taskpacifist:taskpacifist /data /var/lib/taskpacifist
COPY --from=builder /src/target/release/taskpacifist-server /usr/local/bin/taskpacifist-server
COPY --from=builder /src/target/release/tp /usr/local/bin/tp
ENV TASKPACIFIST_ADDR=0.0.0.0:8080 \
    TASKPACIFIST_DB=/data/taskpacifist.db
EXPOSE 8080
VOLUME ["/data"]
USER taskpacifist
ENTRYPOINT ["taskpacifist-server"]
