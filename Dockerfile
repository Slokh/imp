FROM rust:1.100-slim-bookworm AS build
WORKDIR /src
RUN apt-get update && apt-get install -y --no-install-recommends git pkg-config && rm -rf /var/lib/apt/lists/*
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN cargo build --release --locked

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/* \
  && useradd --system --uid 10001 --home /data imp && mkdir -p /data && chown imp /data
COPY --from=build /src/target/release/imp /usr/local/bin/imp
USER imp
ENV IMP_DATA_DIR=/data
CMD ["imp"]
