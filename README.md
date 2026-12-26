# 🔮 Crystal

*A GitHub webhook relay that holds deliveries until your client collects them.*

Crystal receives webhooks on a small public host and stores them on disk. Your
client connects outwards, reads them as server-sent events, and confirms each
one. The client's machine needs no open port.

______________________________________________________________________

## Why Crystal?

- **Your client can be away**: GitHub does not redeliver failed webhooks by
  itself. Crystal reports success to GitHub only once a delivery is safely on
  disk, and keeps it until your client confirms it. The queue holds 10,000
  deliveries or 2 GiB by default. Once it is full, new deliveries are refused,
  and you must redeliver them from GitHub.
- **You can check the original**: Your client receives the exact bytes that
  GitHub signed, with the signature.
- **The public host holds little**: It knows the webhook secret and which
  client certificates to accept. Your GitHub App's private key stays at home.

______________________________________________________________________

## Quick start

### Installation

You need [rustup](https://rustup.rs/), clang and
[mold](https://github.com/rui314/mold). The repository pins its own toolchain.

```sh
git clone https://github.com/leynos/crystal.git
cd crystal
cargo build
```

### Basic usage

Start the relay with a secret of your choice:

```sh
mkdir -p target
printf 'hello-secret' > target/secret
CRYSTAL_DATABASE=target/queue.redb CRYSTAL_WEBHOOK_SECRET_FILE=target/secret \
  cargo run
```

In a second terminal, play the part of GitHub and send a signed delivery:

```sh
body='{"zen":"Keep it logically awesome."}'
signature=$(printf '%s' "$body" | openssl dgst -sha256 -hmac hello-secret -r | cut -d' ' -f1)
curl -i http://127.0.0.1:8080/webhooks/github \
  -H 'Content-Type: application/json' \
  -H 'X-GitHub-Event: ping' \
  -H 'X-GitHub-Delivery: demo' \
  -H "X-Hub-Signature-256: sha256=$signature" \
  --data-binary "$body"
```

Then collect it as the client. Press `Ctrl+C` to leave the stream:

```sh
curl -N http://127.0.0.1:8081/v1/events
```

The event carries a `receipt_id`. Until you confirm it, the same event comes
back each time you connect:

```sh
curl -i -X POST http://127.0.0.1:8081/v1/receipts/RECEIPT_ID/ack
```

______________________________________________________________________

## Features

- Durable queue in a single [redb](https://github.com/cberner/redb) file
- Ordered delivery, one event at a time, with stable receipts for spotting
  repeats
- Client certificates checked by Caddy against an explicit list
- Prometheus metrics, including the age of the oldest waiting delivery
- An Ansible playbook for a small Scaleway instance with its own data volume

Crystal serves one client at a time and does not look inside deliveries.

______________________________________________________________________

## Learn more

- [Users' guide](docs/users-guide.md) — running the relay and writing a client
- [Deployment guide](docs/deployment-guide.md) — putting it on a server
- [OpenAPI description](openapi/crystal.yaml) — the HTTP interface
- [Design](docs/crystal-design.md) — what it guarantees, and how
- [Developers' guide](docs/developers-guide.md) — working on Crystal

______________________________________________________________________

## Licence

ISC — see [LICENSE](LICENSE) for details.

______________________________________________________________________

## Contributing

Contributions are welcome! Please see [AGENTS.md](AGENTS.md) for guidelines.
