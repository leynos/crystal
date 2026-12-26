"""A stateful stand-in for the Scaleway API calls that the role makes.

State lives in memory. ``GET /state`` returns it, with every change request, so
that the scenario can check what the role did.
"""

import http.server
import json
import ssl
import sys
import urllib.parse
from typing import Any

type Resource = dict[str, Any]

INSTANCE = "/instance/v1/zones/fr-par-1"
VOLUMES = "/block/v1/zones/fr-par-1/volumes"
TOKEN = "fake-secret"
STATE: dict[str, list[Any]] = {
    "changes": [],
    "ips": [],
    # Belongs to another project, so a missing project filter would show.
    "servers": [{"id": "other", "name": "crystal", "project": "p2", "tags": []}],
    "security_groups": [],
    "rules": [],
    "volumes": [],
}
IMAGES: list[Resource] = [
    {"id": "image-arm", "compatible_commercial_types": ["COPARM1-2C-8G"]},
    {"id": "image-1", "compatible_commercial_types": ["DEV1-S", "STARDUST1-S"]},
]


def add(kind: str, prefix: str, body: Resource, **fields: Any) -> Resource:
    """Store a new resource and return it."""
    resource = {"id": f"{prefix}-{len(STATE[kind])}", **body, **fields}
    STATE[kind].append(resource)
    return resource


def find(kind: str, resource_id: str) -> Resource:
    """Return a stored resource."""
    return next(item for item in STATE[kind] if item["id"] == resource_id)


class Handler(http.server.BaseHTTPRequestHandler):
    """Route requests to the state above."""

    def do_GET(self) -> None:
        """Answer a query."""
        url = urllib.parse.urlsplit(self.path)
        query = dict(urllib.parse.parse_qsl(url.query))
        if url.path == "/state":
            self.answer(STATE)
        elif url.path == "/marketplace/v2/local-images":
            self.answer({"local_images": IMAGES})
        elif self.is_authorized():
            self.answer(self.query(url.path, query))

    def query(self, path: str, query: dict[str, str]) -> Resource:
        """Return the resource or list at a path."""
        project = query.get("project", query.get("project_id"))
        lists = {
            f"{INSTANCE}/servers": "servers",
            f"{INSTANCE}/ips": "ips",
            f"{INSTANCE}/security_groups": "security_groups",
            VOLUMES: "volumes",
        }
        if path in lists:
            kind = lists[path]
            owned = [
                item
                for item in STATE[kind]
                if project in (None, item.get("project", item.get("project_id")))
            ]
            return {kind: owned, "total_count": len(owned)}
        if path.endswith("/rules"):
            return {"rules": STATE["rules"]}
        resource_id = path.rsplit("/", 1)[1]
        if path.startswith(f"{INSTANCE}/images/"):
            return {"image": {"id": resource_id}}
        if path.startswith(VOLUMES):
            return find("volumes", resource_id)
        return {"server": find("servers", resource_id)}

    def do_POST(self) -> None:
        """Apply a change."""
        if not self.is_authorized():
            return
        path = urllib.parse.urlsplit(self.path).path
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        STATE["changes"].append([path, body])
        self.answer(self.change(path, body), 201)

    def change(self, path: str, body: Resource) -> Resource:
        """Create or alter a resource."""
        if path == f"{INSTANCE}/security_groups":
            return {"security_group": add("security_groups", "group", body)}
        if path.endswith("/rules"):
            return {"rule": add("rules", "rule", body)}
        if path == f"{INSTANCE}/servers":
            group = {"id": body.pop("security_group")}
            server = add(
                "servers",
                "server",
                body,
                state="stopped",
                security_group=group,
                public_ips=[],
            )
            return {"server": server}
        if path == f"{INSTANCE}/ips":
            server = {"id": body.pop("server")}
            address = add(
                "ips", "ip", body, address="192.0.2.1", server=server, reverse=None
            )
            find("servers", server["id"])["public_ips"] = [
                # The API also lists IPv6 addresses, which the relay does not use.
                {"id": "v6", "address": "2001:db8::1", "family": "inet6"},
                {"id": address["id"], "address": address["address"], "family": "inet"},
            ]
            return {"ip": address}
        if path == VOLUMES:
            size = body.pop("from_empty")["size"]
            return add(
                "volumes", "volume", body, size=size, status="available", references=[]
            )
        server_id = path.split("/")[-2]
        if path.endswith("/attach-volume"):
            volume = find("volumes", body["volume_id"])
            volume["status"] = "in_use"
            volume["references"] = [
                {"product_resource_id": server_id, "status": "attached"}
            ]
        else:
            find("servers", server_id)["state"] = "running"
        return {"server": find("servers", server_id)}

    def is_authorized(self) -> bool:
        """Refuse a request without the expected key."""
        if self.headers.get("X-Auth-Token") == TOKEN:
            return True
        self.answer({"message": "denied"}, 401)
        return False

    def answer(self, body: Resource, status: int = 200) -> None:
        """Send JSON."""
        payload = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)


def main() -> None:
    """Serve HTTPS with the certificate and key named on the command line."""
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 443), Handler)
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.load_cert_chain(sys.argv[1], sys.argv[2])
    server.socket = context.wrap_socket(server.socket, server_side=True)
    server.serve_forever()


if __name__ == "__main__":
    main()
