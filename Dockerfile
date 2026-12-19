FROM rust:1.100-alpine AS builder

WORKDIR /build

COPY . .

RUN cargo build --release --locked


FROM alpine:3.25

# same folder as in the Node.js version, so that the config volume can stay as it is
WORKDIR /usr/src/app

COPY --from=builder /build/target/release/blechadler /usr/local/bin/

VOLUME "/usr/src/app/config"

USER nobody

ENTRYPOINT [ "blechadler" ]
