"""Lay the original pre-bundle executables out using I1's installer in a disposable checkout."""
from pathlib import Path
import sys

tree = Path(sys.argv[1])
# Both old servers accept credentials only in the environment. This private bridge
# reads systemd's credential files inside the process before it execs the real binary.
legacy = tree/"packaging/legacy.py"
legacy.write_text("""import os, sys
from pathlib import Path
def env():
    pg = Path(os.environ["INFR_POSTGRES_PASSWORD_FILE"]).read_text().strip()
    ch = Path(os.environ["INFR_CLICKHOUSE_PASSWORD_FILE"]).read_text().strip()
    return dict(os.environ, INFR_POSTGRES_URL="postgres://infrensic:"+pg+"@127.0.0.1:15432/infrensic", INFR_CLICKHOUSE_PASSWORD=ch)
if __name__ == "__main__":
    os.execve(sys.argv[1], sys.argv[1:], env())
""")
unit = tree/"packaging/units/infrensic-server.service"
unit.write_text(unit.read_text().replace("ExecStart=/opt", "ExecStart=/usr/bin/python3 -I /opt/infrensic/current/legacy.py /opt"))
p = tree/"packaging/server.py"
s = p.read_text()
a = s.index('    identity = AGENT / "identity"', s.index("def provision"))
s = s[:a]+'''    sys.path.insert(0, str(STAGE))
    import legacy
    os.environ.update(env)
    env = legacy.env()
'''+s[a:]
s = s.replace('run(BIN / "infr-server", "token", "--data", SERVER, "--minutes", "10", "--to", staged, env=env)',
              'write(staged, subprocess.check_output([BIN / "infr-server", "token", "--data", SERVER, "--minutes", "10"], env=env))')
s = s.replace('BIN / "infr-agent", "enrol"', 'BIN / "enrol-from-file", "enrol"')
a, b = s.index('    secret(ingest, False)'), s.index('\n\n\ndef main():')
s = s[:a]+'''    write(ingest, subprocess.check_output([BIN / "infr-server", "ingest-token", "--project", project, "--name", project], env=env).strip())
'''+s[b:]
a, b = s.index("    page = subprocess.check_output"), s.index("    collector_host")
p.write_text(s[:a]+'    page = "http://127.0.0.1:7480/"\n'+s[b:])
p = tree/"packaging/owner.py"
s = p.read_text()
a, b = s.index('    with tempfile.TemporaryDirectory'), s.index('\n\n\nif __name__')
p.write_text(s[:a]+'''    private(folder / "infr.toml", f'url = "http://127.0.0.1:7480"\\ntoken_file = "{login}"\\n'.encode())
'''+s[b:])
# Old enrol takes the ticket in argv. Use the candidate enrol client only for the
# one-time handshake. All observation, ingress, storage and reads run the pinned release.
p = tree/"packaging/release.sh"
s = p.read_text().replace('cp -R ui/dist', 'install -m 755 "$INFR_FIXTURE_ENROL" "$bundle/bin/enrol-from-file"\ncp packaging/legacy.py "$bundle/"\ncp -R ui/dist')
p.write_text(s)
