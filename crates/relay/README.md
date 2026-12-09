# rustcord-relay

Self-hosted, **untrusted** relay for Rustcord (ARCHITECTURE.md §8): deployed
when peers cannot connect directly (NAT). The relay authenticates nodes with
Noise IK over TCP, forwards opaque end-to-end-encrypted payloads between them,
and stores offline messages ("mail") sealed in a `redb` database.

It never sees plaintext application payloads: the Noise transport only
protects the client↔relay hop, and mail bodies are persisted exactly as
received. A malicious relay learns metadata only (sizes, timestamps, node ids).

## Configuration

`relay.toml`:

```toml
listen = "0.0.0.0:47812"          # TCP listen address (47812 = relay port)
network_secret = "<base32>"       # required; base32 of the 32-byte network secret
identity_path = "relay-identity.key"  # relay identity (created if missing)
mailbox_path = "relay-mailbox.redb"   # redb database for offline mail
mailbox_ttl_hours = 720           # queued mail time-to-live
max_mailbox_items = 10000         # global live-item cap
max_frame_bytes = 65536           # sealed frame size limit
rate_limit_per_sec = 100          # inbound frames per connection per second
```

Run:

```sh
cargo run -p rustcord-relay -- path/to/relay.toml
```

Logs go to stderr via `tracing` (honours `RUST_LOG`, defaults to `info`);
`Ctrl-C` triggers a graceful shutdown.

Limits enforced per connection: frames ≤ `max_frame_bytes`, 100 frames/s
(token bucket) — exceeding either sends `Error{413/429}` and closes; mailbox
items ≤ 32 KiB, ≤ 500 per node, ≤ `max_mailbox_items` globally, TTL-expired
items are purged lazily and by a 60 s sweep. Duplicate node ids displace the
previous connection (last-wins) so reconnects take over stale sessions.

## Security notes

- The network secret is bound into the Noise prologue: clients on a different
  network cannot complete the handshake.
- Clients pin the relay's node id (its Ed25519 public key) for the IK
  handshake; the relay's identity file must be distributed out of band.
- Node ids are self-claimed in `Hello` after authentication. A spoofer can
  only receive ciphertext addressed to the victim, which it cannot decrypt.

## Deployment

### systemd

```ini
[Unit]
Description=Rustcord relay
After=network-online.target

[Service]
ExecStart=/usr/local/bin/rustcord-relay /etc/rustcord/relay.toml
WorkingDirectory=/var/lib/rustcord
Restart=on-failure
User=rustcord
AmbientCapabilities=CAP_NET_BIND_SERVICE

[Install]
WantedBy=multi-user.target
```

### Docker

The crate is pure Rust (no C toolchain needed). A minimal image:

```dockerfile
FROM rust:1-slim AS build
WORKDIR /src
COPY . .
RUN cargo build --release -p rustcord-relay

FROM debian:bookworm-slim
COPY --from=build /src/target/release/rustcord-relay /usr/local/bin/rustcord-relay
VOLUME /data
WORKDIR /data
EXPOSE 47812
CMD ["rustcord-relay", "/data/relay.toml"]
```

Run with `docker run -v $PWD/relay.toml:/data/relay.toml -p 47812:47812 ...`.
