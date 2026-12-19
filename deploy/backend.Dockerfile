# Panel API. Build from the repository root: docker build -f deploy/backend.Dockerfile .
FROM rust:1-bookworm AS build
WORKDIR /src
COPY Cargo.toml ./
COPY src src
COPY backend backend
COPY installer installer
RUN cargo build --release -p odoo-community-backend

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*
COPY --from=build /src/target/release/odoo-community-backend /usr/local/bin/odoo-community-backend
ENV SERVER_ADDR=0.0.0.0:8081 RUST_LOG=info
CMD ["odoo-community-backend"]
