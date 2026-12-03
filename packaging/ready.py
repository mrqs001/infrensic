"""A database start completes only after its published port serves the configured database."""
import http.client
from pathlib import Path
import subprocess
import sys
import time

# The installed release stays as verified: no bytecode is written beside it.
sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
import doctor
import runtime


def clickhouse():
    query = """SELECT toUInt64(anyIf(value, name='max_server_memory_usage')),
        anyIf(value, name='max_server_memory_usage_to_ram_ratio'),
        anyIf(value, name='memory_worker_dynamic_hard_limit'),
        anyIf(value, name='memory_worker_use_cgroup'),
        anyIf(value, name='memory_worker_correct_memory_tracker') FROM system.server_settings"""
    # The password goes only to this installation's container, identified on the connection.
    key = doctor.checked_file(doctor.ETC, "credentials/clickhouse", 0, 0o600, 128).decode().strip()
    status, body = doctor.http_read(19124, "POST", "/", {"X-ClickHouse-Key": key}, query,
                                    database=doctor.database_container("clickhouse"))
    return status == 200 and body.split() == [b"1932735283", b"0.9", b"0", b"1", b"1"]


def postgres():
    # The image's temporary bootstrap postmaster only accepts Unix sockets.
    obj = doctor.database_container("postgres")
    return subprocess.run(runtime.command(obj, "exec", obj["Id"], "pg_isready", "-q",
                           "-h", "127.0.0.1", "-d", "infrensic", "-U", "infrensic"),
                          stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL).returncode == 0


if __name__ == "__main__":
    check = {"clickhouse": clickhouse, "postgres": postgres}[sys.argv[1]]
    deadline = time.monotonic() + 120
    while time.monotonic() < deadline:
        try:
            if check():
                sys.exit(0)
        except (OSError, ValueError, KeyError, subprocess.SubprocessError, http.client.HTTPException):
            pass
        time.sleep(0.25)
    sys.exit(f"{sys.argv[1]} did not answer with its installed settings within two minutes.")
