"""Fail closed on engine sources in Git or distribution inputs. Never run a package."""
import argparse
import gzip
import hashlib
import io
import json
import lzma
import os
import re
import subprocess
import sys
import tarfile
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
LOCK = ROOT / "packaging/windows/gnb-win64.json"
PREVIOUS_17 = LOCK.with_name("gnb-win64-0.5.0-17.json")
PREVIOUS_18_23 = LOCK.with_name("gnb-win64-0.5.0-18-23.json")
RUNTIME = {"gnb.exe", "gnb_ctl.exe", "gnb_crypto.exe", "gnb_es.exe", "wintun.dll",
           "LICENSE.txt", "NOTICE.txt", "WINTUN-LICENSE.txt"}
SOURCE = re.compile(
    rb'(?im)^[ \t]*(?:#[ \t]*(?:include[ \t]*["<](?:[^"<> \n]*/)?gnb[^/"<> \n]*\.h[">]'
    rb'|(?:define|ifndef|ifdef)[ \t]+_?gnb_\w+)|(?:static[ \t]+)?gnb_(?:core|node|packet_filter)_t[ \t]*\*'
    rb'|/\*[^\x00]{0,100}gnbdev[^\x00]{0,250}GNU General Public License)'
)
ENGINE_PATH = re.compile(
    r'(?i)(?:^|/)(?:[^/]*gnb[^/]*/(?:src|libs|conf|keys)/|(?:open)?gnb[^/]*\.(?:c|cc|cpp|h|hpp|zip|tar|gz|7z|rar)$'
    r'|(?:open)?gnb[-_].*source|(?:open)?gnb(?:_ctl|_es|_crypto)?(?:\.exe)?$)'
)
PACKED = (b'PK\x03\x04', b'PK\x05\x06', b'7z\xbc\xaf', b'Rar!', b'\x1f\x8b',
          b'BZh', b'\xfd7zXZ', b'\x28\xb5\x2f\xfd', b'MSCF')
LIMIT = 256 << 20
LICENSE = (ROOT / "LICENSE").read_bytes()


def reject(name, why):
    raise ValueError(f"{name}: {why}")


def inspect_data(name, data, *, tracked=False):
    if ENGINE_PATH.search(name):
        reject(name, "private engine path")
    if not tracked and re.search(r'(?i)(?:\.(?:c|cpp|cc|h|hpp|rs|dart|patch|diff|key|pem|pfx|7z|zip|tar|gz|rar|xz)|/makefile(?:\.[^/]*)?)$', name):
        reject(name, "source, private file or nested archive")
    # Flutter's NOTICES.Z is a gzip notice. Verify the decompressed content too.
    if not tracked and name.endswith('/flutter_assets/NOTICES.Z') and data.startswith(b'\x1f\x8b'):
        with gzip.GzipFile(fileobj=io.BytesIO(data)) as stream:
            data = stream.read(LIMIT + 1)
    if len(data) > LIMIT or data.startswith(PACKED) or data[257:262] == b'ustar':
        reject(name, "oversize or unreviewed archive")
    if tracked and data.startswith(b'MZ') and b'Inno Setup Setup Data ' in data:
        reject(name, "installer in Git")
    if data.startswith(b'version https://git-lfs.github.com/spec/v1'):
        reject(name, "unreviewed LFS object")
    if SOURCE.search(data):
        reject(name, "GNB C source signature")


def check_git():
    # Check the index, not worktree copies that may differ from the next commit.
    paths = subprocess.check_output(["git", "ls-files", "--stage", "-z"], cwd=ROOT).split(b'\0')
    with subprocess.Popen(["git", "cat-file", "--batch"], cwd=ROOT,
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE) as git:
        for row in filter(None, paths):
            meta, raw = row.split(b'\t', 1)
            mode, oid, stage = meta.split()
            name = os.fsdecode(raw)
            if mode not in (b'100644', b'100755') or stage != b'0':
                reject(name, "unreviewed link, submodule or conflict")
            if name.lower().startswith(('vendor/gnb', 'vendor/opengnb', 'private/gnb')):
                reject(name, "private GNB directory in Git")
            git.stdin.write(oid + b'\n')
            git.stdin.flush()
            header = git.stdout.readline().split()
            if len(header) != 3 or header[:2] != [oid, b'blob'] or int(header[2]) > LIMIT:
                reject(name, "invalid or oversized Git object")
            data = git.stdout.read(int(header[2]))
            if git.stdout.read(1) != b'\n':
                reject(name, "truncated Git object")
            inspect_data(name, data, tracked=True)
        git.stdin.close()
        if git.wait():
            reject(ROOT, "failed to read Git index")
    print(f"Checked {len(paths)-1} indexed paths")


def check_archive(path, windows=False, *, previous_17=False, previous_18_23=False):
    historical = previous_17 or previous_18_23
    if historical and (not windows or (previous_17 and previous_18_23)):
        reject(path, "select one historical Windows baseline")
    lock = PREVIOUS_17 if previous_17 else PREVIOUS_18_23 if previous_18_23 else LOCK
    pins = json.loads(lock.read_bytes())["files"]
    if set(pins) != RUNTIME:
        reject(lock, "unexpected GNB runtime allowlist")
    seen = set()
    names = set()
    runtime = set()
    notice = None
    total = 0

    def check_member(name, length, read):
        nonlocal total, notice
        total += length
        if length > LIMIT or total > 2 * LIMIT or len(seen) >= 20000:
            reject(name, "archive exceeds review limits")
        if (not name or '\\' in name or ':' in name or name.casefold() in seen or
                any(p in ('', '.', '..') or p.endswith((' ', '.')) for p in name.split('/'))):
            reject(name, "ambiguous archive path")
        seen.add(name.casefold())
        names.add(name)
        data = read()
        if len(data) != length:
            reject(name, "truncated entry")
        if windows and name.casefold().startswith('gnb/'):
            leaf = name[4:]
            if not name.startswith("gnb/") or leaf not in RUNTIME:
                reject(name, "unapproved GNB runtime file")
            if hashlib.sha256(data).hexdigest().upper() != pins[leaf]:
                reject(name, "GNB digest mismatch")
            if leaf == "NOTICE.txt":
                notice = data
            runtime.add(leaf)
        else:
            inspect_data(name, data)
        if name in ("LICENSE", "assets/YQdesk-LICENSE.txt") and data != LICENSE:
            reject(name, "YQdesk license differs from repository")

    if not windows and path.name.endswith('.tar.gz'):
        with tarfile.open(path, 'r:gz') as archive:
            for item in archive:
                if not item.isfile():
                    reject(item.name, "unexpected tar member")
                check_member(item.name, item.size, lambda: archive.extractfile(item).read())
        required = 'LICENSE'
    else:
        with zipfile.ZipFile(path) as archive:
            for name in archive.namelist():
                if name.replace('\\', '/').casefold().endswith('opengnb-source.zip'):
                    reject(name, "legacy GNB source archive")
            for item in archive.infolist():
                if not item.is_dir():
                    check_member(item.filename, item.file_size, lambda: archive.read(item))
        required = 'LICENSE' if windows else 'assets/YQdesk-LICENSE.txt'
    if (runtime or historical) and runtime != RUNTIME:
        reject(path, "partial GNB runtime")
    if required not in names:
        reject(path, "missing Apache-2.0 license")
    print(f"Checked {path.name}: {len(seen)} files, {len(runtime)} GNB components")
    return notice


def check_setup(path, *, expected_notice=None):
    # The Windows build uses a single Inno Setup solid LZMA2 stream.
    # This additional check can also inspect an old installer without executing it.
    if path.stat().st_size > LIMIT:
        reject(path, "oversize installer")
    raw = path.read_bytes()
    marker = b'zlb\x1a'
    offset = raw.find(marker)
    if (not raw.startswith(b'MZ') or offset < 0
            or raw.find(b'Inno Setup Setup Data ', 0, offset) < 0):
        reject(path, "unrecognized installer layout")
    start = offset + len(marker)
    if len(raw) <= start or raw[start] > 30:
        reject(path, "invalid LZMA2 dictionary")
    prop = raw[start]
    size = (2 | (prop & 1)) << (prop // 2 + 11)
    decoder = lzma.LZMADecompressor(format=lzma.FORMAT_RAW, filters=[
        {"id": lzma.FILTER_LZMA2, "dict_size": size}])
    payload = decoder.decompress(raw[start+1:], max_length=LIMIT)
    if not decoder.eof or not payload:
        reject(path, "invalid or oversized installer payload")
    # LZMA2 data can contain the four marker bytes by chance. Only bytes
    # beyond the decoder's end of stream can start another solid stream.
    if marker in decoder.unused_data:
        reject(path, "unexpected second installer stream")
    if (re.search(rb'opengnb-source\.zip|gnb[/\\]src[/\\]', payload, re.I)
            or SOURCE.search(payload) or zipfile_signature(payload)):
        reject(path, "embedded GNB sources or nested archive")
    if LICENSE not in payload:
        reject(path, "missing Apache-2.0 license in installer")
    if expected_notice is not None and expected_notice not in payload:
        reject(path, "installer GNB notice differs from the verified portable runtime")
    print(f"Checked {path.name}: installer payload")


def zipfile_signature(data):
    # Compiled libraries contain the four-byte ZIP magic itself. Require an
    # actual local header followed by a central directory and end record.
    start = data.find(b'PK\x03\x04')
    if start < 0:
        return False
    return bool(re.search(rb'PK\x01\x02.{24}[\x01-\xff]\x00.{16}[a-zA-Z0-9_./-]{3,}', data[start:], re.S)
                and data.find(b'PK\x05\x06', start) >= 0)


def check_distribution():
    # A maintainer records approval for exactly this set of licensed inputs.
    digest = hashlib.sha256(LOCK.read_bytes()).hexdigest()
    if os.getenv("YQDESK_GNB_REDISTRIBUTION_SHA256", "").lower() != digest:
        reject(LOCK, "runtime-only distribution needs separate rights approval for this manifest")


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--tracked', action='store_true')
    parser.add_argument('--distribution', action='store_true')
    previous = parser.add_mutually_exclusive_group()
    previous.add_argument('--upgrade-from-17', action='store_true',
                          help='check only the previous +17 Windows lab pair against its Dev pins')
    previous.add_argument('--upgrade-from-18-23', action='store_true',
                          help='check only the previous +18 through +23 Windows lab pair')
    parser.add_argument('--windows', type=Path)
    parser.add_argument('--setup', type=Path)
    parser.add_argument('--archive', type=Path)
    args = parser.parse_args()
    if not any(vars(args).values()):
        parser.error('select a check')
    if args.upgrade_from_17 or args.upgrade_from_18_23:
        if not args.windows or not args.setup or args.archive or args.distribution or args.tracked:
            option = '--upgrade-from-17' if args.upgrade_from_17 else '--upgrade-from-18-23'
            parser.error(f'{option} requires only --windows and --setup')
    try:
        if args.tracked:
            check_git()
        if args.distribution:
            check_distribution()
        notice = None
        if args.windows:
            notice = check_archive(args.windows, windows=True, previous_17=args.upgrade_from_17,
                                   previous_18_23=args.upgrade_from_18_23)
        if args.setup:
            check_setup(args.setup, expected_notice=notice)
        if args.archive:
            check_archive(args.archive)
    except (ValueError, OSError, zipfile.BadZipFile, tarfile.TarError, lzma.LZMAError) as error:
        sys.exit(f"GNB distribution check failed: {error}")
