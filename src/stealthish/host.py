"""Native layout for the two distribution targets. No acquisition at import time."""
import json
import platform
import struct
import sys
from pathlib import Path

from .errors import StartupError

WINDOWS = sys.platform == 'win32'
RENDERING = 'windows-native' if WINDOWS else 'linux-vulkan'
ENV_PYTHON = 'Scripts/python.exe' if WINDOWS else 'bin/python'
NODE = 'node.exe' if WINDOWS else 'node'


def target_key():
    if struct.calcsize('P') != 8 or platform.machine().lower() not in {'amd64', 'x86_64'}:
        raise StartupError('UNSUPPORTED_PLATFORM')
    if WINDOWS and sys.getwindowsversion().build >= 22000:
        return 'win32-x64'
    if sys.platform == 'linux':
        return 'linux-x64'
    raise StartupError('UNSUPPORTED_PLATFORM')


def windows_distribution():
    return json.loads(Path(__file__).with_name('windows-x64.json').read_bytes())
