"""Check the deployed relay from the outside, as GitHub and a consumer would."""

import base64
import hashlib
import hmac
import http.client
import json
import pathlib
import socket
import ssl
import subprocess
import time

CERTIFICATES = pathlib.Path("/root/certificates")
SERVER_CA = "/var/lib/caddy/.local/share/caddy/pki/authorities/local/root.crt"
BODY = b'{"action":"completed"}'


class Connection(http.client.HTTPSConnection):
    """Reach the relay's name without DNS."""

    def connect(self):
        """Connect to this host while checking the certificate's name."""
        raw = socket.create_connection(("127.0.0.1", self.port), 10)
        self.sock = self._context.wrap_socket(raw, server_hostname=self.host)


def connect(port, certificate=None):
    """Open a verified connection, with an optional client certificate."""
    context = ssl.create_default_context(cafile=SERVER_CA)
    if certificate:
        path = CERTIFICATES / certificate
        context.load_cert_chain(f"{path}.pem", f"{path}.key")
    return Connection("relay.test", port, context=context, timeout=10)


def status(port, method, path, certificate=None):
    """Return the status of a request without a body."""
    return answer(connect(port, certificate), method, path)


def deliver(body, headers):
    """Return the status of a delivery, sent as GitHub sends it."""
    return answer(connect(443), "POST", "/webhooks/github", body, headers)


def answer(connection, *request):
    """Send a request and return its status, or ``refused`` when TLS fails."""
    try:
        connection.request(*request)
        return connection.getresponse().status
    except (ssl.SSLError, ConnectionError):
        return "refused"
    finally:
        connection.close()


def first_event(certificate):
    """Return the data of the first event on a new stream."""
    connection = connect(8443, certificate)
    connection.request("GET", "/v1/events")
    response = connection.getresponse()
    while line := response.readline():
        if line.startswith(b"data: "):
            connection.close()
            return json.loads(line.removeprefix(b"data: "))
    raise AssertionError("the stream ended without an event")


def expect(label, actual, expected):
    """Fail with a message unless the values match."""
    if actual != expected:
        raise AssertionError(f"{label}: got {actual!r}, expected {expected!r}")


def main():
    """Run every check."""
    digest = hmac.new(b"molecule-secret", BODY, hashlib.sha256).hexdigest()
    headers = {
        "X-Hub-Signature-256": f"sha256={digest}",
        "X-GitHub-Delivery": "guid",
        "X-GitHub-Event": "check_run",
    }
    wait_for_health()
    expect("signed", deliver(BODY, headers), 202)
    expect("altered", deliver(BODY + b" ", headers), 401)
    for path in ("/v1/events", "/metrics", "/webhooks/github/x"):
        expect(f"public {path}", status(443, "GET", path), 404)
    for certificate in (None, "unlisted", "foreign"):
        answer = status(8443, "GET", "/metrics", certificate)
        expect(f"certificate {certificate}", answer, "refused")
    for certificate in ("current", "next"):
        answer = status(8443, "GET", "/metrics", certificate)
        expect(f"certificate {certificate}", answer, 200)

    before = first_event("current")
    expect("body", base64.b64decode(before["body_base64"]), BODY)
    subprocess.run(["systemctl", "kill", "-s", "KILL", "crystal"], check=True)
    time.sleep(1)
    wait_for_health()
    expect("event after a kill", first_event("current"), before)
    ack = f"/v1/receipts/{before['receipt_id']}/ack"
    expect("acknowledgement", status(8443, "POST", ack, "current"), 204)


def wait_for_health():
    """Wait for Caddy's certificate and the relay."""
    for _ in range(60):
        try:
            if status(443, "GET", "/healthz") == 204:
                return
        except FileNotFoundError:
            pass
        time.sleep(0.5)
    raise AssertionError("the relay did not become healthy")


if __name__ == "__main__":
    main()
