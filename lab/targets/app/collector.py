#!/usr/bin/env python3
"""Add an independent file copy to every collector pipeline.
An optional OTLP/HTTP mirror uses a bounded queue and retry window.
The TLS gate supplies its CA and extends both bounds to cover an outage."""
import argparse
import yaml

MIRROR = {
    "compression": "gzip",
    "encoding": "proto",
    "timeout": "10s",
    "retry_on_failure": {"enabled": True, "max_elapsed_time": "60s"},
    # Small and few: a mirror that cannot keep up drops its own data and holds little memory.
    "sending_queue": {"enabled": True, "queue_size": 50, "num_consumers": 2},
}

def main():
    p = argparse.ArgumentParser()
    p.add_argument("fixture")
    p.add_argument("out")
    p.add_argument("--mirror")
    p.add_argument("--token")
    p.add_argument("--ca")
    p.add_argument("--queue", type=int, default=50)
    p.add_argument("--retry-s", type=int, default=60)
    a = p.parse_args()
    config = yaml.safe_load(open(a.fixture))
    config["exporters"]["file/copy"] = {"path": "/copy/${env:POD_NAME}.jsonl"}
    if a.mirror:
        mirror = dict(MIRROR, endpoint=a.mirror, headers={"Authorization": f"Bearer {a.token}"})
        mirror["sending_queue"] = dict(MIRROR["sending_queue"], queue_size=a.queue)
        mirror["retry_on_failure"] = {"enabled": True, "max_elapsed_time": f"{a.retry_s}s"}
        if a.ca:
            mirror["tls"] = {"ca_file": a.ca}
        config["exporters"]["otlphttp/infrensic"] = mirror
    for pipeline in config["service"]["pipelines"].values():
        pipeline["exporters"].append("file/copy")
        if a.mirror:
            pipeline["exporters"].append("otlphttp/infrensic")
    yaml.safe_dump(config, open(a.out, "w"), sort_keys=False)

if __name__ == "__main__":
    main()
