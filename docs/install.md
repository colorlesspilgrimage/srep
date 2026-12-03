# Installation

## Docker (recommended)

```bash
docker compose up --build
```

Or pull a release image:

```bash
docker pull <your-registry>/srep:2.0.0
docker run -d --name srep -p 3000:3000 -v srep-data:/data \
  -e SREP_ORIGIN=https://your.host \
  -e SREP_RP_ID=your.host \
  <your-registry>/srep:2.0.0
```

Set `SREP_DATABASE_URL` to a `postgres://` URL instead of the default SQLite volume when using Postgres.

## Bare metal

1. Rust 1.89 (`rust-toolchain.toml`).
2. `cargo build --release -p srep-server`
3. Build the WASM UI once: `./scripts/build-wasm.sh`
4. Run with `SREP_DATABASE_URL`, `SREP_ORIGIN`, and `SREP_RP_ID` set (see `.env.example`).

```bash
export SREP_DATABASE_URL=sqlite:/tmp/srep.db
export SREP_ORIGIN=http://127.0.0.1:3000
export SREP_RP_ID=localhost
./target/release/srep-server
```

The `srep` CLI (`cargo build -p srep-cli`) provides `reset-auth`, `backup`, and `restore` (SQLite only; see [import-export.md](import-export.md)).

## TLS

Terminate TLS with Caddy, nginx, or Traefik in front of port 3000. Set `SREP_ORIGIN` to the public HTTPS origin.

### Large imports behind a proxy

Importing a big Anki package or srep archive (up to `SREP_IMPORT_MAX_BYTES`, 200 MiB by default) uploads the file in one request and then waits for the server to read it, which can take a minute or more. Proxy defaults are tuned for small requests and will cut this off, so raise them for srep's host:

```nginx
location / {
    proxy_pass http://127.0.0.1:3000;
    client_max_body_size 256m;      # nginx default is 1m
    proxy_request_buffering off;    # stream the upload instead of spooling it to nginx's disk first
    proxy_read_timeout 900s;        # default 60s; applies while the import runs
    proxy_send_timeout 900s;
}
```

Caddy (`reverse_proxy`) sets no body limit or response timeout unless you add one. A CDN in front may also cap request bodies (100 MB on some plans), which is a reason to import through the server's own address. See [import-export.md](import-export.md#large-imports) for what a large import needs from the server.

## Upgrade from v1

See [v2-upgrade.md](v2-upgrade.md). Back up first (`srep backup --out backup.zip`), pull the new image or rebuild, restart — migrations run on boot.
