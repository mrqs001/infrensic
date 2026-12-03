"""Write the login as the installing user. A retry can only publish identical bytes."""
import grp
import hashlib
import json
import os
import pwd
from pathlib import Path
import stat
import subprocess
import sys
import tempfile


def private_group_write(info):
    """Group write on the owner's config directory is harmless when the group is the owner's own
    private group: named for the owner, its primary group, and no other account in it."""
    try:
        group, user = grp.getgrgid(info.st_gid), pwd.getpwuid(os.getuid())
    except KeyError:
        return 0
    alone = group.gr_name == user.pw_name and user.pw_gid == info.st_gid \
        and set(group.gr_mem) <= {user.pw_name} \
        and not any(p.pw_gid == info.st_gid and p.pw_uid != user.pw_uid for p in pwd.getpwall())
    return 0o020 if alone else 0


def private(path, data):
    if path.is_symlink():
        sys.exit(f"Remove the link at {path} before installing the login.")
    if path.exists():
        info = path.stat()
        if (not stat.S_ISREG(info.st_mode) or info.st_uid != os.getuid()
                or stat.S_IMODE(info.st_mode) != 0o600 or path.read_bytes() != data):
            sys.exit(f"There is a different file at {path}. Move it aside before installing.")
        return
    with tempfile.NamedTemporaryFile(dir=path.parent) as staged:
        staged.write(data)
        staged.flush()
        os.fsync(staged.fileno())
        os.link(staged.name, path)
        fd = os.open(path.parent, os.O_DIRECTORY)
        try:
            os.fsync(fd)
        finally:
            os.close(fd)


def main():
    home = Path.home()
    config = home / ".config"
    folder = config / "infrensic"
    login = folder / "console.token"
    if sys.argv[1:2] == ["--export"]:
        with os.fdopen(os.open(folder/sys.argv[2], os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW), "rb") as file:
            info = os.fstat(file.fileno())
            if not stat.S_ISREG(info.st_mode) or info.st_uid != os.getuid() or stat.S_IMODE(info.st_mode) != 0o600:
                sys.exit("Check the owner and permissions of the installed login.")
            print(json.dumps(dict(gid=info.st_gid, content=file.read().hex())))
        return
    if sys.argv[1:2] == ["--remove"]:
        if config.is_symlink() or folder.is_symlink():
            sys.exit("The owner login folder changed. Check it before removing the login.")
        expected = json.load(sys.stdin.buffer)
        for path in sys.argv[2:]:
            if path != "--config":
                file = Path(path)
                if file.is_symlink() or (file.exists() and not file.is_file()):
                    print(f"Kept changed login file {file}.")
                elif file.exists():
                    content = file.read_bytes()
                    if file.name == "console.token":
                        content = content.strip()
                    if hashlib.sha256(content).hexdigest() == expected[file.name]:
                        file.unlink()
                    else:
                        print(f"Kept changed login file {file}.")
        for path in ([folder, config] if "--config" in sys.argv else [folder]):
            if path.is_dir() and not any(path.iterdir()):
                path.rmdir()
        return
    for path in (config, folder):
        if path.is_symlink():
            sys.exit(f"The login directory {path} must be a directory owned by you.")
        path.mkdir(mode=0o700, exist_ok=True)
        info = path.stat()
        if info.st_uid != os.getuid() or info.st_mode & (0o077 if path == folder else 0o022) & ~private_group_write(info):
            sys.exit(f"Check the owner and permissions of {path} before installing the login.")
    if sys.argv[1:] == ["--restore"]:
        saved = json.load(sys.stdin.buffer)
        for name in ("console.token", "infr.toml"):
            with tempfile.NamedTemporaryFile(dir=folder, delete=False) as staged:
                staged.write(bytes.fromhex(saved[name]["content"]))
                os.fchown(staged.fileno(), -1, saved[name]["gid"])
                staged.flush()
                os.fsync(staged.fileno())
            os.replace(staged.name, folder/name)
        return
    private(login, sys.stdin.buffer.read())
    with tempfile.TemporaryDirectory(dir=folder) as tmp:
        subprocess.run(["/usr/local/bin/infr", "login", "--token-file", login, "--url", "http://127.0.0.1:7480"],
                       env=dict(os.environ, XDG_CONFIG_HOME=tmp), check=True, stdout=subprocess.DEVNULL)
        private(folder / "infr.toml", (Path(tmp) / "infrensic/infr.toml").read_bytes())


if __name__ == "__main__":
    try:
        main()
    except OSError as error:
        sys.exit(str(error))
