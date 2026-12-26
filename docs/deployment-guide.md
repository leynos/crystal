# Deployment guide

The playbook in `deploy/` creates a Scaleway instance with a data volume and
runs the relay on it behind Caddy. Running it creates resources that Scaleway
charges for: a STARDUST1-S instance, an IPv4 address and a 10 GB block storage
volume.

The roles are tested in containers against a fake Scaleway API. Formatting is
tested on a file. No test covers the real API, a real volume, a certificate
from a public authority, or SELinux.

## Before the first run

The controller needs `uv`, the Rust toolchain and an SSH key that is registered
in the Scaleway project. Its C library must not be newer in the symbols it
offers than Rocky Linux 10's glibc 2.39; build the binary on Rocky Linux 10 or
Ubuntu 24.04 when in doubt.

1. Build the relay with `make release`.
2. Create an API key in Scaleway that may manage instances and block storage in
   one project. Export its secret as `SCW_SECRET_KEY`.
3. Copy `deploy/group_vars/all.yml.example` to `deploy/group_vars/all.yml` and
   replace the values. Set `relay_host_binary` to the binary's path if Cargo
   builds outside `target/`.
4. Put the webhook secret and the consumer's certificates in `deploy/secrets/`.
   Git ignores that directory and `all.yml`.

The following commands create a webhook secret, a certificate authority and one
consumer certificate. The relay's host receives only `webhook-secret`,
`client-ca.pem` and `consumer.pem`. Keep `client-ca.key` offline.

```sh
(
set -eu
umask 077
mkdir -p deploy/secrets
cd deploy/secrets
openssl rand -hex 32 | tr -d '\n' > webhook-secret
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes \
  -days 3650 -subj '/CN=Relay client authority' \
  -addext 'keyUsage=critical,keyCertSign,cRLSign' \
  -keyout client-ca.key -out client-ca.pem
openssl req -new -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes \
  -subj '/CN=consumer' -keyout consumer.key -out consumer.csr
printf 'extendedKeyUsage=clientAuth\n' > consumer.ext
openssl x509 -req -in consumer.csr -CA client-ca.pem -CAkey client-ca.key \
  -CAcreateserial -days 365 -extfile consumer.ext -out consumer.pem
)
```

The parentheses keep the change of directory from affecting later commands.

## Run the playbook

From the repository's root directory:

```sh
make deploy-collections
cd deploy
uv run --locked --project molecule --python 3.12 ansible-playbook site.yml
```

SSH asks to confirm the new host's key. The playbook prints the host's address;
point the relay's DNS name at it. Caddy keeps trying to obtain a certificate
until the name resolves.

Then add a webhook in GitHub with the payload URL
`https://relay.example.com/webhooks/github`, the content type
`application/json` and the contents of `webhook-secret`. GitHub sends a `ping`,
which the relay stores like any other delivery.

Check the consumer's access from `deploy/`, after replacing `relay.example.com`
with the relay's DNS name:

```sh
curl --cert secrets/consumer.pem --key secrets/consumer.key \
  https://relay.example.com:8443/metrics
```

Then give the consumer three files over a secure channel:

- `secrets/consumer.key`, which identifies the consumer. Move it, because the
  controller does not need it again.
- `secrets/consumer.pem`, its certificate. Copy it, because the playbook reads
  it on every run.
- `secrets/webhook-secret`, with which the consumer checks `signature_256`. Copy
  it, because the playbook reads it on every run.

## Later changes

Running the playbook again applies changed settings and changes nothing else.

- **New release:** Build it and run the playbook. The queue is kept, and the
  consumer reconnects.
- **Consumer certificate:** List the old and new certificates in
  `relay_host_client_certificates`, run the playbook, switch the consumer, then
  remove the old one and run it again. Removing a certificate from the list
  revokes it.
- **Webhook secret:** Give the consumer the new secret as well as the old one,
  and have it accept a signature made with either. Then change the secret in
  GitHub and in `webhook-secret`, and run the playbook. Remove the old secret
  from the consumer only after it has processed every delivery that the relay
  accepted before it restarted with the new secret, which includes any that
  arrived while the playbook ran. Those keep signatures made with the old
  secret. The relay rejects deliveries signed with the other secret while
  GitHub and the relay differ, so redeliver those from GitHub.
- **SSH networks:** Adding a network opens it. Removing one does not close it;
  delete its rule from the security group in Scaleway.

## Safeguards

- The playbook never deletes, detaches, resizes or reformats a volume, and it
  refuses a volume that belongs to another instance.
- It formats a volume only if every byte is zero, which it checks once, before
  the first use. A volume with a damaged file system therefore stops the
  playbook and can still be recovered. So does a volume whose formatting was
  interrupted; format that one by hand.
- It refuses an existing security group that accepts inbound traffic by default.
- It refuses an instance name that is part of another instance's name in the
  project, because the Scaleway module cannot tell them apart.
- The relay does not start without its volume mounted, so it cannot begin an
  empty queue on the system disk.
- systemd passes the secret to the relay as a credential. The secret does not
  appear in the unit, the environment or the logs.

Removing the deployment is a manual step in Scaleway. Deleting the volume
deletes every unacknowledged delivery.
