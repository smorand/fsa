# Production image of FSA (linux/amd64): a build stage with the pinned toolchain, a small runtime.
FROM rust:bookworm AS build
RUN apt-get update && apt-get install -y --no-install-recommends \
      cmake clang pkg-config libssl-dev ca-certificates git && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY . .
# The toolchain pinned by rust-toolchain.toml is fetched by rustup on first use.
# Two jobs keep the build inside the memory the shared VPS has left.
ARG CARGO_BUILD_JOBS=2
ENV CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS}
RUN cargo build --release -p fsa --features all-backends \
 && cp target/release/fsa /usr/local/bin/fsa

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends \
      ca-certificates libssl3 && rm -rf /var/lib/apt/lists/* \
 && useradd --uid 10001 --home-dir /data --shell /usr/sbin/nologin fsa \
 && mkdir -p /data && chown fsa /data
COPY --from=build /usr/local/bin/fsa /usr/local/bin/fsa
USER fsa
# HOME is the data folder: admin.db, volumes, blobs, search and the key live under it.
ENV HOME=/data
VOLUME /data
EXPOSE 5002
ENTRYPOINT ["fsa"]
CMD ["serve", "--port", "5002"]
