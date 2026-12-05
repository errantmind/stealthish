"""Extract a verified retail installer without executing it or modifying system Chrome."""
import hashlib
import ntpath
import os
import shutil
import subprocess
import tarfile
import tempfile
from pathlib import Path
from threading import Timer

from .errors import StartupError
from .ownership import private_directory
from .release import child, digest

MAX_INSTALLER = 600 * 1024 * 1024
MAX_CONTENT = 1500 * 1024 * 1024


def verify_google_signature(path, *, chrome_version=''):
    # Paths are data, not part of the PowerShell command. No profile or execution-policy changes.
    shell = Path(os.environ['SystemRoot']) / 'System32/WindowsPowerShell/v1.0/powershell.exe'
    command = ("$ErrorActionPreference='Stop'; $s=Get-AuthenticodeSignature -LiteralPath $env:ST_CHECK_FILE; "
               "if ($s.Status -ne 'Valid' -or $s.SignerCertificate.Subject -notmatch '(?:^|,\\s*)O=Google LLC(?:,|$)') { exit 1 }; "
               "if ($env:ST_CHROME_VERSION) { $v=(Get-Item -LiteralPath $env:ST_CHECK_FILE).VersionInfo; "
               "if ($v.ProductName -ne 'Google Chrome' -or $v.ProductVersion -ne $env:ST_CHROME_VERSION) { exit 1 } }")
    # Windows PowerShell 5.1 must discover its own Security module, even under pwsh.
    env = {key: value for key, value in os.environ.items() if key.casefold() != 'psmodulepath'}
    env.update(ST_CHECK_FILE=str(path), ST_CHROME_VERSION=chrome_version)
    result = subprocess.run([shell, '-NoProfile', '-NonInteractive', '-Command', command],
                            env=env,
                            timeout=45, check=False,
                            stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    if result.returncode:
        raise StartupError('ACQUISITION_FAILED')


def unpack_retail(archive, target, browser, tar_program):
    # The release manifest identifies the BN/CHROME.7Z resource in these exact PE bytes.
    # Copy only that resource. Windows' inbox bsdtar reads it without installing 7-Zip.
    payload = browser['payload']
    size, offset = payload['size'], payload['offset']
    if (type(size) is not int or type(offset) is not int or not 0 < size <= MAX_INSTALLER
            or not 0 <= offset <= browser['size'] - size or archive.stat().st_size != browser['size']
            or browser['size'] > MAX_INSTALLER or digest(archive) != browser['sha256']):
        raise StartupError('ACQUISITION_FAILED')
    if target.exists():
        raise StartupError('RELEASE_EXISTS')
    if os.name == 'nt':
        verify_google_signature(archive)
    private_directory(target)
    try:
        with tempfile.TemporaryDirectory(dir=target.parent) as work:
            compressed = Path(work) / 'chrome.7z'
            checksum = hashlib.sha256()
            with archive.open('rb') as source, compressed.open('xb') as out:
                source.seek(offset)
                remaining = size
                while remaining:
                    block = source.read(min(remaining, 1024 * 1024))
                    if not block:
                        raise StartupError('ACQUISITION_FAILED')
                    out.write(block)
                    checksum.update(block)
                    remaining -= len(block)
            if checksum.hexdigest() != payload['sha256']:
                raise StartupError('ACQUISITION_FAILED')
            # Transcode to a stream. Never let the external archiver choose output paths.
            with subprocess.Popen([tar_program, '-cf', '-', '--format', 'pax', '@chrome.7z'],
                                  cwd=work, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                                  stderr=subprocess.DEVNULL) as process:
                timer = Timer(180, process.kill)
                timer.start()
                try:
                    seen = set()
                    total = 0
                    with tarfile.open(fileobj=process.stdout, mode='r|', stream=True) as files:
                        for item in files:
                            parts = item.name.split('/')
                            key = item.name.casefold()
                            if (len(seen) >= 4096 or key in seen or parts[0] != 'Chrome-bin'
                                    or any(p in {'', '.', '..'} or ntpath.isreserved(p) for p in parts)
                                    or not (item.isdir() or item.isreg()) or item.size < 0):
                                raise StartupError('ACQUISITION_FAILED')
                            seen.add(key)
                            path = child(target, item.name)
                            if item.isdir():
                                private_directory(path)
                                continue
                            total += item.size
                            if total > MAX_CONTENT:
                                raise StartupError('ACQUISITION_FAILED')
                            private_directory(path.parent)
                            with files.extractfile(item) as source, path.open('xb') as out:
                                shutil.copyfileobj(source, out, length=1024 * 1024)
                    # bsdtar can pad the final block. Consume padding before waiting for exit.
                    if len(process.stdout.read(65537)) > 65536 or process.wait(timeout=5):
                        raise StartupError('ACQUISITION_FAILED')
                finally:
                    timer.cancel()
                    if process.poll() is None:
                        process.kill()
        exe = child(target, browser['executable'])
        dll = child(target, 'Chrome-bin/' + browser['version'] + '/chrome.dll')
        for image in (exe, dll):
            with image.open('rb') as source:
                if source.read(2) != b'MZ':
                    raise StartupError('ACQUISITION_FAILED')
                source.seek(60)
                source.seek(int.from_bytes(source.read(4), 'little'))
                if source.read(6) != b'PE\0\0\x64\x86':
                    raise StartupError('ACQUISITION_FAILED')
            if os.name == 'nt':
                verify_google_signature(image, chrome_version=browser['version'])
    except BaseException:
        shutil.rmtree(target)
        raise
