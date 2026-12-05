"""Foreground JSON-lines interface. No listeners or background workers."""
import argparse
import asyncio
from dataclasses import replace
import json
import os
from pathlib import Path
import signal
import sys

from .config import SessionConfig, default_paths
from .errors import MESSAGES, StealthishError
from .host import ENV_PYTHON, WINDOWS
from .ownership import ProfileLock
from .protocol import CAPABILITIES, MAX_LINE, Request, Result
from .release import child, load_release
from .session import BrowserSession


def emit(value):
    sys.stdout.write(json.dumps(value, ensure_ascii=False, allow_nan=False) + "\n")
    sys.stdout.flush()


def status(config):
    lock = ProfileLock(config.data_dir)
    busy = False
    try:
        lock.acquire()
    except StealthishError as error:
        if error.code != "PROFILE_BUSY":
            raise
        busy = True
    try:
        # No browser launch, driver connection, or profile/site-data access.
        release = load_release(config, audit=True)
        marker = config.data_dir / "state/blocker.json"
        blocker = json.loads(marker.read_bytes()) if marker.is_file() else {}
        return {"schemaVersion": 1, "code": "OK", "capabilities": CAPABILITIES, "release": config.release,
                "profileBusy": busy, "platform": release.metadata["platform"],
                "appVersion": release.metadata["appVersion"],
                "browserVersion": release.metadata["browserVersion"],
                "blockerVersion": blocker.get("version", "not installed"),
                "blockerProvider": blocker.get("provider", "store"),
                "validation": release.metadata["validation"],
                "blockerConfigured": (config.data_dir / "state/blocker.json").is_file()}
    finally:
        lock.close()


async def run(config, *, parent_pipe=False):
    loop = asyncio.get_running_loop()
    transport = None
    if WINDOWS:
        # Anonymous stdin pipes from Node are not asyncio overlapped-read handles.
        async def readline():
            return await asyncio.to_thread(sys.stdin.buffer.readline, MAX_LINE + 2)
    else:
        reader = asyncio.StreamReader(limit=MAX_LINE + 1)
        transport, _ = await loop.connect_read_pipe(lambda: asyncio.StreamReaderProtocol(reader), sys.stdin.buffer)
        readline = reader.readline
    pending_line = None
    active = None
    owner = asyncio.current_task()

    def interrupt():
        if active and not active.done():
            active.cancel()
        else:
            owner.cancel()

    if not WINDOWS:
        loop.add_signal_handler(signal.SIGINT, interrupt)
        loop.add_signal_handler(signal.SIGTERM, owner.cancel)
    try:
        async with BrowserSession(config) as session:
            while True:
                try:
                    line = await (pending_line if pending_line is not None else readline())
                    pending_line = None
                except ValueError:
                    emit(Result(None, status="error", code="INVALID_REQUEST").to_dict())
                    return 2
                if not line:
                    return 0
                if len(line.rstrip(b"\r\n")) > MAX_LINE:
                    emit(Result(None, status="error", code="INVALID_REQUEST").to_dict())
                    return 2
                try:
                    request = Request.parse(json.loads(line.decode("utf-8")))
                except (ValueError, UnicodeError, StealthishError):
                    emit(Result(None, status="error", code="INVALID_REQUEST").to_dict())
                    return 2
                active = asyncio.create_task(session.execute(request))
                try:
                    if parent_pipe and request.operation != 'close':
                        # Pi has a single outstanding request. On Windows it closes stdin
                        # to cancel that session instead of killing Python with SIGINT.
                        pending_line = asyncio.create_task(readline())
                        done, _ = await asyncio.wait((active, pending_line), return_when=asyncio.FIRST_COMPLETED)
                        if pending_line in done and not pending_line.result():
                            active.cancel()
                    result = await active
                except asyncio.CancelledError:
                    result = Result(request.id, status="cancelled", code="CANCELLED",
                                    effect="unknown", warnings=["The action was not retried."])
                finally:
                    active = None
                emit(result.to_dict())
                if request.operation == "close":
                    return 0
    finally:
        if pending_line is not None:
            pending_line.cancel()
        if transport is not None:
            transport.close()
            loop.remove_signal_handler(signal.SIGINT)
            loop.remove_signal_handler(signal.SIGTERM)


def selected_environment(config, argv):
    """A CLI caller follows the selected release; Python API callers select their own env."""
    root = child(config.data_dir / "releases", config.release)
    environment = root / "env"
    if environment.is_dir() and Path(sys.prefix).resolve() != environment.resolve():
        python = environment / ENV_PYTHON
        if not python.is_file():
            raise StealthishError('RELEASE_INVALID')
        command = [str(python), '-I', '-B', '-m', 'stealthish', *argv]
        if WINDOWS:
            import subprocess
            raise SystemExit(subprocess.call(command))
        os.execv(python, command)


def main(argv=None):
    if WINDOWS:
        sys.stdout.reconfigure(encoding='utf-8', newline='\n')
    argv = sys.argv[1:] if argv is None else argv
    parser = argparse.ArgumentParser(prog="stealthish", description="Standalone browser with pinned release setup.")
    sub = parser.add_subparsers(dest="command", required=True)
    for name in ("run", "status", "prepare", "activate", "recover", "ensure", "_verify"):
        item = sub.add_parser(name)
        item.add_argument("--data-dir", type=Path)
        if name in ("run", "status"):
            item.add_argument("--config", type=Path)
        if name == "run":
            item.add_argument("--headed", action="store_true", help="Explicit human access; automation is blocked.")
            item.add_argument("--tab-policy", choices=("strict", "lru"))
            item.add_argument('--parent-pipe', action='store_true', help=argparse.SUPPRESS)
        if name in ("prepare", "activate", "_verify"):
            item.add_argument("--release", required=True)
        if name == "recover":
            item.add_argument("--accept-data-loss", action="store_true")
        if name == "ensure":
            item.add_argument("--manifest", type=Path, required=True)
            item.add_argument("--sha256", required=True)
        if name == "_verify":
            item.add_argument("--owner-fd", type=int, required=True)
            item.add_argument("--initialize", action="store_true")
    args = parser.parse_args(argv)
    try:
        if args.command not in ("run", "status"):
            from . import maintenance
            root = (args.data_dir or default_paths()[1]).expanduser().resolve()
            if args.command == "_verify":
                asyncio.run(maintenance.verify_child(root, args.release, args.owner_fd, args.initialize))
                return 0
            if args.command == "ensure":
                from .provision import ensure
                result = ensure(root, args.manifest, args.sha256)
            elif args.command == "prepare":
                result = maintenance.prepare(root, args.release)
            elif args.command == "activate":
                result = maintenance.activate(root, args.release)
            else:
                result = maintenance.recover(root, accept_data_loss=args.accept_data_loss)
            emit(result)
            return 0
        config = SessionConfig.load(args.config, data_dir=args.data_dir)
        selected_environment(config, argv)
        if args.command == "status":
            emit(status(config))
            return 0
        config = replace(config, headless=not args.headed,
                         tab_policy=args.tab_policy or config.tab_policy)
        return asyncio.run(run(config, parent_pipe=args.parent_pipe))
    except (KeyboardInterrupt, asyncio.CancelledError):
        return 130
    except StealthishError as error:
        # Pi can display the terminal blocker diagnostic. Keep it free of driver output.
        message = MESSAGES.get(error.code, 'Blocker setup failed.') if error.code.startswith('BLOCKER_') else str(error)
        print(f"{error.code}: {message}", file=sys.stderr)
        return 2
    except Exception:
        print("STARTUP_ERROR: Startup failed. Details and inputs are omitted.", file=sys.stderr)
        return 2
