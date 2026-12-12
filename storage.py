import fcntl
import os
from contextlib import contextmanager
from pathlib import Path
from tempfile import NamedTemporaryFile


class DuplicateKey(ValueError):
    pass


def unique_object(pairs):
    obj = dict(pairs)
    if len(obj) != len(pairs):
        raise DuplicateKey
    return obj


def xdg_home(variable, default):
    path = Path(os.getenv(variable, ""))
    return path if path.is_absolute() else Path.home() / default


def directory(value):
    path = Path(value).resolve(strict=True)
    if not path.is_dir():
        raise NotADirectoryError
    return str(path)


@contextmanager
def locked(path, *, wait=True):
    path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    with path.with_suffix(path.suffix + ".lock").open("a") as stream:
        fcntl.flock(stream, fcntl.LOCK_EX | (0 if wait else fcntl.LOCK_NB))
        yield


def replace(path, text):
    with NamedTemporaryFile(dir=path.parent, mode="w", encoding="utf8", delete=False) as f:
        try:
            f.write(text + "\n")
            f.flush()
            os.fsync(f.fileno())
            os.replace(f.name, path)
        except BaseException:
            Path(f.name).unlink(missing_ok=True)
            raise
    fd = os.open(path.parent, os.O_DIRECTORY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def setting(items, name, entry, update):
    if name in items:
        if items[name] == entry:
            return "unchanged"
        if update is not True:
            return "conflict"
        status = "updated"
    else:
        status = "added"
    items[name] = entry
    return status
