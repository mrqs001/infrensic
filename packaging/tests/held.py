"""Disposable guest only. Save actual replies and ask exactly the same questions on recovery."""
import http.client
import json
from pathlib import Path
import ssl
import struct
import sys
import time

root = Path("/root/held")
board = "/v1/projects/orchard/dashboards/overview"
login = Path("/home/install-owner/.config/infrensic/console.token").read_text().strip()


def api(method, path, body=None, headers=None):
    con = http.client.HTTPConnection("127.0.0.1", 7480, timeout=30)
    try:
        con.request(method, path, json.dumps(body) if body is not None else None,
                    {"Authorization":"Bearer "+login, "Content-Type":"application/json", **(headers or {})})
        r = con.getresponse()
        if r.status not in (200, 201):
            raise SystemExit(f"{method} {path} returned HTTP {r.status}.")
        return json.load(r), r.getheader("ETag")
    finally:
        con.close()


def field(tag, data):
    n = len(data)
    size = bytearray()
    while n >= 128:
        size.append((n & 127) | 128)
        n >>= 7
    return bytes([8*tag+2, *size, n]) + data


def payload(word):
    # ExportLogsServiceRequest / ResourceLogs / ScopeLogs / LogRecord. Set the
    # event time once; retries use the saved bytes, including that original time.
    resource = field(1, field(1, b"service.name") + field(2, field(1, b"gate-sender")))
    record = b"\x09" + struct.pack("<Q", time.time_ns()) + field(5, field(1, word))
    expired = b"\x09" + struct.pack("<Q", 1) + field(5, field(1, b"outside retention"))
    return field(1, field(1, resource) + field(2, field(2, record) + field(2, expired)))


def send(data):
    ctx = ssl.create_default_context(cafile="/var/lib/infrensic/server/ca.pem")
    con = http.client.HTTPSConnection("127.0.0.1", 4318, context=ctx, timeout=10)
    try:
        con.request("POST", "/v1/logs", data, {"Content-Type":"application/x-protobuf",
                    "Authorization":"Bearer "+(root/"sender").read_text().strip()})
        r = con.getresponse()
        if r.status != 200:
            raise SystemExit(f"Sender's protobuf export returned HTTP {r.status}.")
        return r.read()
    finally:
        con.close()


def questions(cut):
    at, k, version = cut
    graph = api("GET", f"/v1/graph?at={at}&k={k}")[0]
    # Each execution measures its own latency. Keep the entire answer at V and K.
    del graph["read_ms"], graph["took_ms"]
    if not graph["graph"]["workloads"]:
        raise SystemExit(f"The held host map was empty at V {at}, K {k}.")
    lines = api("GET", f"/v1/app/logs?from={at-600_000_000_000}&to={at}&k={k}&limit=100")[0]["lines"]
    routes = sorted((r["attrs"].get("route"), r["body"]) for r in lines if r["service"] == "orchard")
    copies = [r["k"] for r in lines if r["body"] == "held first copy"]
    if len(routes) != 17 or len(copies) != 1:
        raise SystemExit(f"At V {at}, K {k} found {len(routes)} orchard requests and {len(copies)} first copies; wanted 17 and 1.")
    return dict(graph=graph, project=api("GET", f"/v1/projects/orchard?version={version}")[0],
                routes=routes, copies=copies, history=api("GET",board+"/versions")[0],
                dashboard=api("GET",board)[0], senders=api("GET","/v1/projects/orchard/tokens")[0])


def main():
    if sys.argv[1] == "save":
        root.mkdir(mode=0o700)
        doc, tag = api("GET", board)
        doc["title"] = "Orchard, edited by hand"
        api("PUT", board, doc, {"If-Match":tag})
        token = api("POST", "/v1/projects/orchard/tokens", {"name":"second-orchard"})[0]
        (root/"sender").write_text(token["token"])
        body = payload(b"held first copy")
        (root/"body").write_bytes(body)
        reply = send(body)
        if b"older than this server keeps them" not in reply:
            raise SystemExit(f"The predecessor did not report the expired row in its {len(reply)}-byte partial reply.")
        (root/"reply").write_bytes(reply)
        if send(body) != (root/"reply").read_bytes():
            raise SystemExit("The predecessor changed the reply to its first identical resend.")
        # The server's own V, which its hosts have looked at (the wall clock's now is past their last
        # scan), once it has passed the line just sent: polled to a deadline, a few scans at most.
        sent, deadline = time.time_ns(), time.monotonic() + 90
        while True:
            now = api("GET", "/v1/now?project=orchard")[0]
            if now["v"] > sent:
                break
            if time.monotonic() > deadline:
                raise SystemExit(f"The server's V {now['v']} did not pass the held line's time {sent} in 90 s.")
            time.sleep(0.5)
        cut = [now["v"], now["k"], now["project"]["version"]]
        (root/"cut").write_text(json.dumps(cut))
        (root/"answers").write_text(json.dumps(questions(cut)))
    else:
        cut = json.loads((root/"cut").read_text())
        old = json.loads((root/"answers").read_text())
        actual = questions(cut)
        for key in old:
            if old[key] != json.loads(json.dumps(actual[key])):
                raise SystemExit(f"Held {key} differs at V {cut[0]}, K {cut[1]}, project version {cut[2]}.")
        if send((root/"body").read_bytes()) != (root/"reply").read_bytes():
            raise SystemExit("The saved request was given a different reply after recovery.")
        send(payload(b"after recovery"))
        now = api("GET", "/v1/now")[0]
        lines = api("GET", f"/v1/app/logs?from={cut[0]-600_000_000_000}&to={time.time_ns()}&k={now['k']}&limit=100")[0]["lines"]
        counts = [sum(r["body"] == word for r in lines) for word in ("held first copy", "after recovery")]
        if counts != [1,1]:
            raise SystemExit(f"Live answers have first and new copy counts {counts}, wanted [1, 1].")
    print("PASS held map, hand-edited dashboard history, 17 orchard requests, second sender and receipt reply")


if __name__ == "__main__":
    main()
