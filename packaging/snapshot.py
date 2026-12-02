"""Portable cold backup. Archive paths are relative to named roots inside private staging."""
import hashlib
import json
import os
import tarfile

import server as s


def digest(path):
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def entry(member, seen):
    parts = member.name.split("/")
    if any(p in ("", ".", "..") for p in parts) or member.name in seen:
        raise ValueError(f"Unexpected or repeated backup path {member.name!r}.")
    if len(parts) > 1 and seen.get("/".join(parts[:-1]), {}).get("type") != "directory":
        raise ValueError(f"Missing directory or link in backup path {member.name!r}.")
    info = dict(uid=member.uid, gid=member.gid, mode=member.mode)
    if member.isdir():
        info["type"] = "directory"
    elif member.isreg():
        info.update(type="file", size=member.size)
    elif member.issym():
        info.update(type="symlink", target=member.linkname)
    elif member.islnk() and seen.get(member.linkname, {}).get("type") == "file":
        info.update(type="hardlink", target=member.linkname, sha256=seen[member.linkname]["sha256"])
    else:
        raise ValueError(f"Unsupported member or link in backup at {member.name!r}.")
    return info


def scan(archive, stage=None):
    seen = {}
    folders = []
    with tarfile.open(archive, "r:") as tar:
        for member in tar:
            info = entry(member, seen)
            path = stage / member.name if stage else None
            if member.isreg():
                sha = hashlib.sha256()
                with tar.extractfile(member) as reader:
                    if path:
                        with path.open("xb") as writer:
                            while block := reader.read(1024 * 1024):
                                writer.write(block)
                                sha.update(block)
                    else:
                        sha = hashlib.file_digest(reader, "sha256")
                info["sha256"] = sha.hexdigest()
            elif member.issym():
                info["sha256"] = hashlib.sha256(os.fsencode(member.linkname)).hexdigest()
                if path:
                    path.symlink_to(member.linkname)
            elif path and member.islnk():
                os.link(stage / member.linkname, path)
            elif path:
                path.mkdir(mode=0o700)
                folders.append((path, member))
            if path and not member.isdir():
                metadata(path, member)
            seen[member.name] = info
    for path, member in reversed(folders):
        metadata(path, member)
    return seen


def metadata(path, member):
    os.chown(path, member.uid, member.gid, follow_symlinks=False)
    if not member.issym():
        path.chmod(member.mode)
    os.utime(path, (member.mtime, member.mtime), follow_symlinks=False)


def save(dest, sources, meta):
    archive = dest / "files.tar"
    with tarfile.open(archive, "x:") as tar:
        for name, source in sources.items():
            tar.add(source, arcname=name)
    manifest = dict(meta, version=1, files=scan(archive), archive_sha256=digest(archive))
    with archive.open("rb") as file:
        os.fsync(file.fileno())
    raw = json.dumps(manifest, sort_keys=True).encode()
    s.write(dest / "manifest.json", raw, uid=os.geteuid())
    s.write(dest / "complete", hashlib.sha256(raw).hexdigest(), uid=os.geteuid())


def verify(dest, stage=None):
    if not (dest / "complete").is_file():
        raise ValueError("This backup was never marked complete. Choose a completed cold backup.")
    raw = (dest / "manifest.json").read_bytes()
    if hashlib.sha256(raw).hexdigest() != (dest / "complete").read_text():
        raise ValueError("The manifest does not match the completed backup.")
    manifest = json.loads(raw)
    archive = dest / "files.tar"
    if manifest["version"] != 1 or digest(archive) != manifest["archive_sha256"]:
        raise ValueError("The archive checksum does not match. The backup is truncated or mixed.")
    if stage and any(stage.iterdir()):
        raise ValueError("Restore staging must be empty.")
    if manifest["files"] != scan(archive, stage):
        raise ValueError("Backup file contents, owners, modes or links differ from the manifest.")
    return manifest
