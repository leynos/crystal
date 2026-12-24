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
from typing import Any, Literal

CERTIFICATES = pathlib.Path("/root/certificates")
SERVER_CA = "/var/lib/caddy/.local/share/caddy/pki/authorities/local/root.crt"
BODY = b'{"action":"completed"}'

type Status = int | Literal["refused"]


class Connection(http.client.HTTPSConnection):
    """Reach the relay's name without DNS."""

    def connect(self) -> None:
        """Connect to this host while checking the certificate's name."""
        raw = socket.create_connection(("127.0.0.1", self.port), 10)
        self.sock = self._context.wrap_socket(raw, server_hostname=self.host)


def connect(port: int, certificate: str | None = None) -> Connection:
    """Prepare a verified connection.

    Parameters
    ----------
    port
        The port on this host.
    certificate
        The name of the client certificate to present, if any.

    Returns
    -------
    Connection
        A connection that opens when it is first used.

    Raises
    ------
    FileNotFoundError
        If Caddy has not created its certificate authority yet.
    """
    context = ssl.create_default_context(cafile=SERVER_CA)
    if certificate:
        path = CERTIFICATES / certificate
        context.load_cert_chain(f"{path}.pem", f"{path}.key")
    return Connection("relay.test", port, context=context, timeout=10)


def status(
    port: int, method: str, path: str, certificate: str | None = None
) -> Status:
    """Send a request without a body.

    Parameters
    ----------
    port
        The port on this host.
    method
        The HTTP method.
    path
        The path to request.
    certificate
        The name of the client certificate to present, if any.

    Returns
    -------
    Status
        The outcome, as `answer` describes it.
    """
    return answer(connect(port, certificate), method, path)


def deliver(body: bytes, headers: dict[str, str]) -> Status:
    """Send a delivery as GitHub does.

    Parameters
    ----------
    body
        The delivery's body.
    headers
        The headers that GitHub adds.

    Returns
    -------
    Status
        The outcome, as `answer` describes it.
    """
    return answer(connect(443), "POST", "/webhooks/github", body, headers)


def answer(connection: Connection, *request: Any) -> Status:
    """Send a request and close the connection.

    Parameters
    ----------
    connection
        The connection to use.
    *request
        The arguments of `http.client.HTTPConnection.request`.

    Returns
    -------
    Status
        The response's status, or ``"refused"`` for any `ssl.SSLError` or
        `ConnectionError`. Those cover a failed handshake and a connection that
        was refused, reset or closed without a response.

    Raises
    ------
    TimeoutError
        If the server stalls, which is not a refusal.
    http.client.HTTPException
        If the response is not valid HTTP, for example `BadStatusLine`.
    OSError
        If the connection fails in any other way.
    """
    try:
        connection.request(*request)
        return connection.getresponse().status
    except (ssl.SSLError, ConnectionError):
        return "refused"
    finally:
        connection.close()


def first_event(certificate: str) -> dict[str, Any]:
    """Open a stream and read one event.

    Parameters
    ----------
    certificate
        The name of the client certificate to present.

    Returns
    -------
    dict[str, Any]
        The event's data.

    Raises
    ------
    AssertionError
        If the stream ends first.
    """
    connection = connect(8443, certificate)
    connection.request("GET", "/v1/events")
    response = connection.getresponse()
    while line := response.readline():
        if line.startswith(b"data: "):
            connection.close()
            return json.loads(line.removeprefix(b"data: "))
    raise AssertionError("the stream ended without an event")


def expect(label: str, actual: object, expected: object) -> None:
    """Check that two values match.

    Parameters
    ----------
    label
        What the values describe.
    actual
        The value that was found.
    expected
        The value that it must equal.

    Raises
    ------
    AssertionError
        If the values differ.
    """
    if actual != expected:
        raise AssertionError(f"{label}: got {actual!r}, expected {expected!r}")


def main() -> None:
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


def wait_for_health() -> None:
    """Wait for Caddy's certificate and the relay.

    Raises
    ------
    AssertionError
        If the relay does not become healthy.
    """
    for _ in range(60):
        try:
            if status(443, "GET", "/healthz") == 204:
                return
        except (FileNotFoundError, TimeoutError):
            pass
        time.sleep(0.5)
    raise AssertionError("the relay did not become healthy")


if __name__ == "__main__":
    main()
