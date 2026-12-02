"""Read a bounded regular file beneath an already opened directory."""
from contextlib import ExitStack
import hashlib
import os
from pathlib import PurePosixPath
import stat
import sys


def read_at(root, name, owners, modes, limit):
    path = PurePosixPath(name)
    if path.is_absolute() or not path.parts or ".." in path.parts:
        raise ValueError("Expected a path below the credential directory.")
    directory = root
    with ExitStack() as opened:
        for part in path.parts[:-1]:
            directory = os.open(part, os.O_DIRECTORY | os.O_NOFOLLOW | os.O_PATH, dir_fd=directory)
            opened.callback(os.close, directory)
        fd = os.open(path.name, os.O_NOFOLLOW | os.O_NONBLOCK | os.O_RDONLY, dir_fd=directory)
        with os.fdopen(fd, "rb") as file:
            st = os.fstat(fd)
            if (not stat.S_ISREG(st.st_mode) or st.st_nlink != 1 or st.st_uid not in owners
                    or stat.S_IMODE(st.st_mode) not in modes or st.st_size > limit):
                raise ValueError("Check the credential file type, owner, link count, size and permissions.")
            data = file.read(limit + 1)
            if len(data) > limit:
                raise ValueError("The credential exceeds the size limit.")
            return data


if __name__ == "__main__":
    # The caller opened only the anchor. Directory traversal and the actual
    # read use the account's kernel permissions, including its access ACLs.
    try:
        if sys.argv[1] == "--collector":
            uid = os.geteuid()
            if uid == 0:
                sys.exit("Run the mounted file check as the collector's unprivileged user.")
            anchor, ca, token = sys.argv[2:]
            owners = {0, uid}
            trust = read_at(int(anchor), ca, owners, {0o400, 0o440, 0o444, 0o600, 0o640, 0o644}, 1 << 20)
            key = read_at(int(anchor), token, owners, {0o400, 0o440, 0o600, 0o640}, 1024)
            print(hashlib.sha256(trust).hexdigest(), hashlib.sha256(key.strip()).hexdigest())
        else:
            anchor, name, uid, mode, limit = sys.argv[1:]
            sys.stdout.buffer.write(read_at(int(anchor), name, {int(uid)}, {int(mode)}, int(limit)))
    except (OSError, ValueError):
        sys.exit("Check the installed file's ownership, permissions and path.")
