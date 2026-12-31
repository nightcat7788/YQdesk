"""Build a local Mac host with the pinned OpenGNB source archive."""
import argparse
import hashlib
import io
import json
import os
from pathlib import Path
import re
import stat
import subprocess
import sys
import tempfile
import zipfile


ROOT = Path(__file__).resolve().parents[1]
MAKEFILES = {"gnb/Makefile.inc", "gnb/Makefile.Darwin"}
SOURCE = re.compile(r"gnb/(src|libs)/(?:[A-Za-z0-9_.+-]+/)*[A-Za-z0-9_.+-]+\.[ch]")


def outside_repo(path: Path) -> Path:
    path = path.resolve(strict=True)
    if path == ROOT or ROOT in path.parents:
        raise ValueError("Keep the source archive and temporary files outside YQdesk")
    return path


def extract_sources(archive: Path, work: Path):
    manifest = json.loads((ROOT / "packaging/windows/gnb-win64.json").read_text("utf-8"))
    expected = manifest["opengnb"]["archiveSha256"]
    raw = outside_repo(archive).read_bytes()
    if not isinstance(expected, str) or hashlib.sha256(raw).hexdigest() != expected.lower():
        raise ValueError("GNB source archive SHA-256 does not match the pinned release")

    # Inspect every name before writing. Read only build inputs from these
    # exact verified bytes, never the archive's configuration or credentials.
    seen = set()
    selected = {}
    with zipfile.ZipFile(io.BytesIO(raw)) as package:
        for item in package.infolist():
            name = item.orig_filename
            key = name.rstrip("/").casefold()
            parts = name[:-1] if item.is_dir() else name
            if (name != item.filename or "\\" in name or ":" in name
                    or any(p in ("", ".", "..") for p in parts.split("/"))):
                raise ValueError("Unsafe GNB archive path")
            if key in seen:
                raise ValueError("Duplicate GNB archive path")
            seen.add(key)
            kind = stat.S_IFMT(item.external_attr >> 16)
            if kind not in (0, stat.S_IFDIR if item.is_dir() else stat.S_IFREG):
                raise ValueError("Unexpected link or special file in GNB archive")
            if name in MAKEFILES or SOURCE.fullmatch(name):
                selected[name] = item
        if not MAKEFILES.union({"gnb/src/cli/gnb.c", "gnb/src/cli/gnb_ctl.c"}) <= selected.keys():
            raise ValueError("GNB archive is missing Mac build inputs")
        for name, item in selected.items():
            target = work / name[len("gnb/"):]
            target.parent.mkdir(parents=True, exist_ok=True)
            with target.open("xb") as out:
                out.write(package.read(item))


def build(archive: Path):
    if sys.platform != "darwin" or os.environ.get("CI") or os.environ.get("GITHUB_ACTIONS"):
        raise ValueError("Run locally on the target Mac, outside CI")
    base = outside_repo(Path(tempfile.gettempdir()))
    with tempfile.TemporaryDirectory(prefix="yqdesk-mac-gnb-", dir=base) as folder:
        work = Path(folder)
        extract_sources(archive, work)
        # Do not inherit Make overrides or compiler flags from the caller.
        make_env = {"PATH": "/usr/bin:/bin:/usr/sbin:/sbin", "TMPDIR": folder}
        for key in ("HOME", "DEVELOPER_DIR"):
            if key in os.environ:
                make_env[key] = os.environ[key]
        subprocess.run(["/usr/bin/make", "-f", "Makefile.Darwin", "gnb", "gnb_ctl"],
                       cwd=work, env=make_env, check=True)
        env = dict(os.environ, YQDESK_MAC_GNB_DIR=folder)
        env.pop("BASH_ENV", None)
        subprocess.run(["/bin/bash", "tools/build-macos-host.sh"], cwd=ROOT, env=env, check=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", type=Path, help="Path to the pinned gnb_1.7.0.zip")
    try:
        build(parser.parse_args().archive.expanduser())
    except (ValueError, KeyError, OSError, zipfile.BadZipFile, subprocess.CalledProcessError) as exc:
        sys.exit(str(exc))
