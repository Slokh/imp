FROM rust:1.100-slim-bookworm AS chef
RUN apt-get update && apt-get install -y --no-install-recommends git pkg-config && rm -rf /var/lib/apt/lists/* \
  && cargo install cargo-chef --locked --version 0.1.78
WORKDIR /src

# The recipe lists only what affects dependencies, so editing src/ leaves the
# cook layer below cached and only imp itself compiles.
FROM chef AS plan
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN cargo chef prepare --recipe-path recipe.json

FROM chef AS build
COPY --from=plan /src/recipe.json recipe.json
RUN cargo chef cook --release --locked --recipe-path recipe.json
COPY Cargo.toml Cargo.lock ./
COPY assets ./assets
COPY src ./src
COPY packages/ui/imp.css packages/ui/tokens.json packages/ui/imp-inter-latin.woff2 ./packages/ui/
COPY apps/stylebook/public ./apps/stylebook/public
COPY apps/home/public ./apps/home/public
RUN cargo build --release --locked

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/* \
  && useradd --system --uid 10001 --no-create-home imp
COPY --from=build /src/target/release/imp /usr/local/bin/imp
USER imp
CMD ["imp"]
