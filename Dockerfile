# The console bundle the gateway embeds in its binary.
FROM node:24-alpine AS console
WORKDIR /console
COPY console/package.json console/package-lock.json ./
RUN npm ci
COPY console/ ./
RUN npm run build

# The gateway binary.
FROM rust:1-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
COPY migrations ./migrations
COPY --from=console /console/dist ./console/dist
RUN cargo build --release --locked -p kalgateway-server --bin kalgateway

# The runtime: the binary, the root certificates https upstreams need, and a
# bootstrap file. Nothing else.
FROM debian:bookworm-slim
COPY --from=build /etc/ssl/certs/ca-certificates.crt /etc/ssl/certs/ca-certificates.crt
RUN useradd --system --uid 10001 --create-home --home-dir /var/lib/kalgateway kalgateway \
 && mkdir -p /etc/kalgateway \
 && printf '%s\n' \
      'log_level: info' \
      'store:' \
      '  url: "file:/var/lib/kalgateway/kalgateway.db"' \
      'proxy:' \
      '  addr: "0.0.0.0:8000"' \
      'control:' \
      '  addr: "0.0.0.0:8001"' \
      'metrics:' \
      '  addr: "0.0.0.0:9100"' \
      > /etc/kalgateway/kalgateway.yaml \
 && chown -R kalgateway:kalgateway /var/lib/kalgateway
COPY --from=build /src/target/release/kalgateway /usr/local/bin/kalgateway
USER kalgateway
WORKDIR /var/lib/kalgateway
# The control and metrics listeners are bound to every interface so they can be
# published; publish 8001 only where you would expose the control API, and keep
# 9100 on a private network: it is unauthenticated.
EXPOSE 8000 8001 9100
ENTRYPOINT ["kalgateway"]
CMD ["--config", "/etc/kalgateway/kalgateway.yaml"]
