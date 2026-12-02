"""Disposable guest only. Copy a sealed backup with one change and seal the copy again, as anyone
able to replace the backup could. Prints the new seal: restore must refuse the copy for its content."""
import hashlib
import io
import json
import re
import sys
import tarfile
from pathlib import Path

sys.path.insert(0, "/tmp/infrensic")
import snapshot  # noqa: E402

source, dest, change = Path(sys.argv[1]), Path(sys.argv[2]), sys.argv[3]
meta = json.loads((source/"manifest.json").read_bytes())
dest.mkdir(mode=0o700)
with tarfile.open(source/"files.tar") as old, tarfile.open(dest/"files.tar", "x:") as new:
    for member in old:
        data = old.extractfile(member).read() if member.isreg() else None
        if change == "setuid" and member.name == "data/postgres/PG_VERSION":
            member.mode |= 0o4000
        elif change == "key-owner" and member.name == "data/server/ca-key.pem":
            member.uid = 0
        elif change == "key-mode" and member.name == "data/server/ca-key.pem":
            member.mode = 0o644
        elif change == "image" and member.name == "config/install.env":
            data = re.sub(rb"(?m)^(POSTGRES_IMAGE=\S+@sha256:)[0-9a-f]{64}$", rb"\g<1>" + b"0"*64, data)
        elif change == "pg-control" and member.name == "data/postgres/global/pg_control":
            # Same size, owner and mode: only PostgreSQL itself finds the control file damaged.
            data = bytes(b ^ 0xff for b in data[:16]) + data[16:]
        if data is not None:
            member.size = len(data)
        new.addfile(member, io.BytesIO(data) if data is not None else None)
    if change == "link":
        link = tarfile.TarInfo("data/clickhouse/escape")
        link.type, link.linkname, link.uid, link.gid, link.mode = tarfile.SYMTYPE, "../../../../etc/shadow", 101, 101, 0o777
        new.addfile(link)
if change == "newer":
    meta["release"] = "f"*40
meta.update(files=snapshot.scan(dest/"files.tar"), archive_sha256=snapshot.digest(dest/"files.tar"))
raw = json.dumps(meta, sort_keys=True).encode()
(dest/"manifest.json").write_bytes(raw)
(dest/"complete").write_text(hashlib.sha256(raw).hexdigest())
for name in ("files.tar", "manifest.json", "complete"):
    (dest/name).chmod(0o600)
print(hashlib.sha256(raw).hexdigest())
