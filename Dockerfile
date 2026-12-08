# 1. Rust: the server binary and the WebAssembly core.
FROM rust:1-bookworm AS rust
RUN rustup target add wasm32-unknown-unknown && cargo install wasm-bindgen-cli --version 0.2.130 --locked
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates crates
RUN cargo build --release -p proofboard-server \
 && cargo build --release -p proofboard-wasm --target wasm32-unknown-unknown \
 && mkdir -p /out/wasm \
 && wasm-bindgen --target web --out-dir /out/wasm --omit-default-module-path target/wasm32-unknown-unknown/release/proofboard_wasm.wasm

# 2. The web app, using the bindings from step 1.
FROM node:22-bookworm-slim AS web
WORKDIR /web
COPY web/package.json web/package-lock.json ./
RUN npm ci
COPY web .
COPY --from=rust /out/wasm src/wasm
RUN npm run build

# 3. Small runtime image: one binary that serves the app and the sync API.
FROM gcr.io/distroless/cc-debian12:nonroot
COPY --from=rust /src/target/release/proofboard-server /usr/local/bin/proofboard-server
COPY --from=web /web/dist /app
ENV PROOFBOARD_ADDR=0.0.0.0:8080 PROOFBOARD_STATIC=/app PROOFBOARD_DB=/data/proofboard.db
VOLUME /data
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/proofboard-server"]
