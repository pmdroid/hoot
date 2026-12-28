"""Run in the guest with python3 -I -S. Never trust Git or follow a workspace link."""
import hashlib
import json
import os
import stat
import sys
import zlib

DIRECTORY = os.O_DIRECTORY | os.O_NOFOLLOW
FILE = os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW


def regular(directory, name, limit):
    with os.fdopen(os.open(name, FILE, dir_fd=directory), "rb") as stream:
        info = os.fstat(stream.fileno())
        if not stat.S_ISREG(info.st_mode) or info.st_size > limit:
            raise ValueError("unsupported file")
        data = stream.read(limit + 1)
        if len(data) != info.st_size:
            raise ValueError("file changed")
        return data, bool(info.st_mode & stat.S_IXUSR)


def read(path, limit, offset=None, chunk=None):
    *parents, name = path.split("/")
    directory = os.open(".", DIRECTORY)
    for parent in parents:
        child = os.open(parent, DIRECTORY, dir_fd=directory)
        os.close(directory)
        directory = child
    if offset is None:
        return regular(directory, name, limit)[0]
    if not stat.S_ISREG(os.stat(name, dir_fd=directory, follow_symlinks=False).st_mode):
        raise ValueError("unsupported file")
    with os.fdopen(os.open(name, FILE, dir_fd=directory), "rb") as stream:
        info = os.fstat(stream.fileno())
        if not stat.S_ISREG(info.st_mode) or not 0 <= offset < info.st_size <= limit:
            raise ValueError("invalid attachment")
        if offset:
            stream.seek(offset)
            return stream.read(chunk)
        data = stream.read(info.st_size)
        if len(data) != info.st_size:
            raise ValueError("file changed")
        return len(data).to_bytes(8, "big") + hashlib.sha256(data).digest() + data[:chunk]


def index(skip, anywhere):
    entries = []
    remaining = 192 * 1024 * 1024

    def walk(directory, prefix):
        nonlocal remaining
        for name in sorted(os.listdir(directory)):
            path = prefix + name
            if len(path.encode()) > 384 or path.count("/") >= 32:
                raise ValueError("invalid path")
            info = os.stat(name, dir_fd=directory, follow_symlinks=False)
            mode = info.st_mode
            if stat.S_ISDIR(mode):
                # Fresh ext4 disks have a root-only recovery directory.
                if path == ".git" or path in skip or name in anywhere or (path == "lost+found" and info.st_uid == 0):
                    continue
                child = os.open(name, DIRECTORY, dir_fd=directory)
                walk(child, path + "/")
                os.close(child)
                continue
            if len(entries) >= 25000:
                raise ValueError("too many files")
            if stat.S_ISLNK(mode):
                entries.append([path, {"link": os.readlink(name, dir_fd=directory)}])
            elif stat.S_ISREG(mode):
                data, executable = regular(directory, name, min(remaining, 16 * 1024 * 1024))
                remaining -= len(data)
                entries.append([path, {"file": hashlib.sha256(data).hexdigest(), "executable": executable}])
            else:
                raise ValueError("unsupported entry")

    walk(os.open(".", DIRECTORY), "")
    return zlib.compress(json.dumps(entries, ensure_ascii=False, separators=(",", ":")).encode())


request = json.loads(sys.argv[1])
if "skip" in request:
    sys.stdout.buffer.write(index(request["skip"], request.get("anywhere", [])))
else:
    sys.stdout.buffer.write(read(**request))
