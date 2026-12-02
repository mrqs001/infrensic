"""Writes the snapshot fixtures. Each fixture is a run directory with a raw/ tree, as a collector leaves it."""
import json, os, sys
root = sys.argv[1]
T0 = 1_800_000_000_000_000_000          # view start
S = 1_000_000_000
T_DECISION = T0 + 840 * S

def attrs(d):
    return [{"key": k, "value": {"stringValue": v}} for k, v in d.items()]

def write(path, text):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w") as f:
        f.write(text)

def jsonl(path, objs):
    write(path, "".join(json.dumps(o, separators=(",", ":")) + "\n" for o in objs))

def span(name, start_s, dur_ns, error=False, trace="0af7651916cd43dd8448eb211c80319c", span_id="b7ad6b7169203331", parent="", kind=2, extra=None):
    s = {"traceId": trace, "spanId": span_id, "parentSpanId": parent, "name": name, "kind": kind,
         "startTimeUnixNano": str(T0 + start_s * S), "endTimeUnixNano": str(T0 + start_s * S + dur_ns),
         "attributes": attrs(extra or {}), "status": {"code": 2} if error else {}}
    return s

def resource_spans(service, spans, ns="otel-demo"):
    return {"resourceSpans": [{"resource": {"attributes": attrs({"service.name": service, "k8s.namespace.name": ns})},
                               "scopeSpans": [{"spans": spans}]}]}

def resource_logs(service, records, ns="otel-demo"):
    return {"resourceLogs": [{"resource": {"attributes": attrs({"service.name": service, "k8s.namespace.name": ns})},
                              "scopeLogs": [{"logRecords": records}]}]}

def log(start_s, sev, body):
    return {"timeUnixNano": str(T0 + start_s * S), "severityNumber": sev, "body": {"stringValue": body}}

# --- otlp_small: spans before and after the decision time, a node metric, a log line
fx = f"{root}/otlp_small/raw"
jsonl(f"{fx}/otlp/telemetry.jsonl", [
    resource_spans("checkout", [span("PlaceOrder", 700, 1_250_000, error=True, extra={"peer.service": "payment"}),
                                span("GetCart", 500, 400_000, span_id="aaaaaaaaaaaaaaaa", kind=3)]),
    resource_spans("frontend", [span("GET /", 900, 2_000_000, span_id="cccccccccccccccc")]),
    # starts before the decision time and ends after it
    resource_spans("frontend", [span("GET /slow", 838, 5 * S, span_id="dddddddddddddddd")]),
    {"resourceMetrics": [{"resource": {"attributes": attrs({"k8s.node.name": "k3s-2"})},
                          "scopeMetrics": [{"metrics": [{"name": "k8s.node.cpu.usage", "unit": "{cpu}",
                                                          "gauge": {"dataPoints": [{"timeUnixNano": str(T0 + 600 * S), "asDouble": 0.42}]}}]}]}]},
    resource_logs("checkout", [log(701, 17, "payment failed: connection refused"), log(950, 9, "order placed")]),
])

# --- otlp_histogram: one cumulative histogram with four bounds
fx = f"{root}/otlp_histogram/raw"
jsonl(f"{fx}/otlp/metrics.jsonl", [
    {"resourceMetrics": [{"resource": {"attributes": attrs({"service.name": "frontend"})},
                          "scopeMetrics": [{"metrics": [{"name": "http.server.duration", "unit": "ms",
        "histogram": {"aggregationTemporality": 2, "dataPoints": [{"timeUnixNano": str(T0 + 60 * S), "count": "10", "sum": 420.5,
                       "bucketCounts": ["1", "2", "3", "3", "1"], "explicitBounds": [5, 10, 25, 50],
                       "attributes": attrs({"http.route": "/api/cart"})}]}}]}]}]},
])

# --- otlp_counter_reset: a cumulative counter that restarts
fx = f"{root}/otlp_counter_reset/raw"
def counter(t, v):
    return {"resourceMetrics": [{"resource": {"attributes": attrs({"service.name": "cart"})},
        "scopeMetrics": [{"metrics": [{"name": "requests.total", "unit": "1",
            "sum": {"aggregationTemporality": 2, "isMonotonic": True, "dataPoints": [{"timeUnixNano": str(T0 + t * S), "asInt": str(v)}]}}]}]}]}
jsonl(f"{fx}/otlp/metrics.jsonl", [counter(10, 100), counter(20, 180), counter(30, 12)])

# --- the three flag fixtures: flagd present in each, plus one ordinary service
for name, extra in [("otlp_flag_fault", "flag changed: cartFailure=on"), ("otlp_pod_fault", "eval"), ("otlp_control", "eval")]:
    fx = f"{root}/{name}/raw"
    jsonl(f"{fx}/otlp/telemetry.jsonl", [
        resource_spans("flagd", [span("ResolveBoolean", 100, 50_000)]),
        resource_spans("flagd-ui", [span("GET /flags", 110, 50_000, span_id="eeeeeeeeeeeeeeee")]),
        resource_spans("cart", [span("GetCart", 120, 300_000, span_id="ffffffffffffffff")]),
        resource_logs("flagd", [log(100, 9, extra)]),
    ])

# --- prom_two_scrapes: two scrapes of one host, a gauge, a counter and a histogram
fx = f"{root}/prom_two_scrapes/raw"
def prom(load, ctx):
    return f"""# HELP node_load1 1m load average.
# TYPE node_load1 gauge
node_load1 {load}
# TYPE node_context_switches_total counter
node_context_switches_total {ctx}
# TYPE http_request_duration_seconds histogram
http_request_duration_seconds_bucket{{handler="/",le="0.1"}} 5
http_request_duration_seconds_bucket{{handler="/",le="+Inf"}} 7
http_request_duration_seconds_sum{{handler="/"}} 1.5
http_request_duration_seconds_count{{handler="/"}} 7
"""
write(f"{fx}/prom/shop-app/{T0 + 15 * S}.prom", prom(0.5, 1000))
write(f"{fx}/prom/shop-app/{T0 + 30 * S}.prom", prom(0.75, 1900))

# --- watch_with_chaos: a Deployment whose image changes, and Chaos Mesh objects that must not show
fx = f"{root}/watch_with_chaos/raw"
def deploy(name, image, replicas=1, ns="otel-demo", restarted=None, env=None):
    ann = {"kubectl.kubernetes.io/restartedAt": restarted} if restarted else {}
    return {"kind": "Deployment", "metadata": {"name": name, "namespace": ns, "labels": {"app.kubernetes.io/component": name}},
            "spec": {"replicas": replicas, "template": {"metadata": {"annotations": ann},
                     "spec": {"containers": [{"name": name, "image": image, "env": env or [], "resources": {"limits": {"memory": "160Mi"}}}]}}}}
def ev(t, typ, obj):
    return {"received_ns": T0 + t * S, "type": typ, "object": obj}
jsonl(f"{fx}/k8s-watch.jsonl", [
    ev(1, "ADDED", deploy("cart", "ghcr.io/demo/cart:3.1.0")),
    ev(1, "ADDED", deploy("ad", "ghcr.io/demo/ad:3.1.0")),
    ev(1, "ADDED", deploy("chaos-controller-manager", "ghcr.io/chaos-mesh/chaos-mesh:v2.8.8", ns="chaos-mesh")),
    ev(610, "MODIFIED", deploy("cart", "ghcr.io/demo/cart:3.1.0-bad")),
    ev(611, "MODIFIED", deploy("chaos-controller-manager", "ghcr.io/chaos-mesh/chaos-mesh:v2.8.9", ns="chaos-mesh")),
    ev(612, "ADDED", {"kind": "NetworkChaos", "metadata": {"name": "payment-delay", "namespace": "otel-demo", "labels": {}}, "spec": {}}),
    ev(620, "MODIFIED", deploy("ad", "ghcr.io/demo/ad:3.1.0", replicas=3)),
    ev(630, "MODIFIED", deploy("ad", "ghcr.io/demo/ad:3.1.0", replicas=3, restarted="2027-01-15T10:10:30Z")),
    {"received_ns": T0 + 700 * S, "type": "GAP", "kind": "Deployment", "from_ns": T0 + 640 * S, "to_ns": T0 + 700 * S, "reason": "watch closed, resumed with a fresh list"},
])

# --- host_watch: fingerprints of unit files every 30 s, one of which changes, and the lab's own timer
fx = f"{root}/host_watch/raw"
def fp(t, kind, name, sha, entity=None):
    o = {"ts_ns": T0 + t * S, "kind": kind, "name": name, "sha256": sha}
    if entity: o["entity"] = entity
    return o
jsonl(f"{fx}/host-watch/shop-app.jsonl", [
    fp(0, "unit", "mid.service", "aaa", "mid"), fp(0, "unit", "front.service", "bbb", "front"), fp(0, "packages", "dpkg", "ppp"),
    fp(30, "unit", "mid.service", "aaa", "mid"), fp(30, "unit", "front.service", "bbb", "front"), fp(30, "packages", "dpkg", "ppp"),
    fp(630, "unit", "mid.service", "ccc", "mid"), fp(630, "unit", "front.service", "bbb", "front"),
    fp(630, "unit", "infr-lab-expire-7f3a.timer", "ttt"), fp(630, "packages", "dpkg", "qqq"),
])

# --- journald: three lines, one from the lab's own stress tool
fx = f"{root}/journald_small/raw"
def jl(t, unit, prio, msg):
    return {"__REALTIME_TIMESTAMP": str((T0 + t * S) // 1000), "_SYSTEMD_UNIT": unit, "PRIORITY": str(prio), "MESSAGE": msg, "_HOSTNAME": "shop-app"}
jsonl(f"{fx}/journald/shop-app.jsonl", [
    jl(10, "mid.service", 6, "listening on 10.77.0.31:7002"),
    jl(620, "mid.service", 3, "upstream connect error: connection refused"),
    jl(621, "cron.service", 6, "started stress-ng --infr-lab --cpu 2"),
    jl(622, "chronyd.service", 6, "Selected source 10.77.0.1"),
])
write(f"{fx}/units.json", json.dumps({"mid.service": "mid", "front.service": "front"}))
write(f"{fx}/access/front.log", f"{T0 + 100 * S} 10.77.0.1:40000 200\n{T0 + 620 * S} 10.77.0.1:40001 502\n")

# --- late_batch: one line arrived after the decision time, although the span in it is older
fx = f"{root}/late_batch/raw"
first = json.dumps(resource_spans("cart", [span("GetCart", 100, 300_000)]), separators=(",", ":")) + "\n"
late = json.dumps(resource_spans("cart", [span("AddItem", 200, 300_000, span_id="1111111111111111")]), separators=(",", ":")) + "\n"
write(f"{fx}/otlp/telemetry.jsonl", first + late)
write(f"{fx}/receipts.json", json.dumps({"otlp/telemetry.jsonl": len(first.encode())}))
print("fixtures written to", root)
