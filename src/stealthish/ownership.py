"""One OS-backed lock. No polling, PID guessing, queue, or lock-file deletion."""
import os
from pathlib import Path
import stat
import sys

from .errors import StartupError


def private_directory(path: Path):
    path.mkdir(mode=0o700, parents=True, exist_ok=True)
    if not path.is_dir() or path.is_symlink():
        raise StartupError("INVALID_CONFIG")
    if sys.platform != "win32":
        if path.stat().st_uid != os.getuid():
            raise StartupError("INVALID_CONFIG")
        path.chmod(0o700)


class ProfileLock:
    def __init__(self, root: Path):
        self.root = root
        self.fd = None

    def acquire(self):
        if self.fd is not None:
            raise StartupError("PROFILE_BUSY")
        private_directory(self.root)
        private_directory(self.root / "state")
        flags = os.O_RDWR | os.O_CREAT | getattr(os, "O_NOFOLLOW", 0)
        path = self.root / "state/owner.lock"
        if sys.platform == 'win32':
            import _winapi
            import msvcrt
            # Deny other writers for the lifetime of this open file, including
            # duplicates inherited by the selected release's verifier.
            try:
                # GENERIC_READ|WRITE, FILE_SHARE_READ, OPEN_ALWAYS, FILE_ATTRIBUTE_NORMAL
                handle = _winapi.CreateFile(str(path), 0xC0000000, 1, 0, 4, 0x80, 0)
            except OSError as error:
                if error.winerror == 32:
                    raise StartupError('PROFILE_BUSY') from None
                raise
            fd = msvcrt.open_osfhandle(handle, os.O_RDWR)
        else:
            fd = os.open(path, flags, 0o600)
        try:
            if not stat.S_ISREG(os.fstat(fd).st_mode):
                raise StartupError("INVALID_CONFIG")
            if sys.platform != 'win32':
                import fcntl
                fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except OSError:
            os.close(fd)
            raise StartupError("PROFILE_BUSY") from None
        except BaseException:
            os.close(fd)
            raise
        self.fd = fd
        return self

    @classmethod
    def adopt(cls, root: Path, fd: int):
        """Use the same open lock description in a maintenance child process."""
        lock = cls(root)
        if sys.platform == 'win32':
            import msvcrt
            fd = msvcrt.open_osfhandle(fd, os.O_RDWR)
            os.set_inheritable(fd, False)
        held = os.fstat(fd)
        expected = (root / "state/owner.lock").lstat()
        if not stat.S_ISREG(held.st_mode) or not os.path.samestat(held, expected):
            if sys.platform == 'win32':
                os.close(fd)
            raise StartupError("PROFILE_BUSY")
        if sys.platform == 'win32':
            lock.fd = fd
        else:
            import fcntl
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            lock.fd = os.dup(fd)
        return lock

    def close(self):
        if self.fd is not None:
            # Closing the descriptor releases the OS lock, including after a crash.
            os.close(self.fd)
            self.fd = None

    def __enter__(self):
        return self.acquire()

    def __exit__(self, *_):
        self.close()
