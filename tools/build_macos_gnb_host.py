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
DARWIN_DRIVER = "src/ifdrv/gnb_ifdrv_darwin.c"
# Same pinned 1.7.0 build inputs and library notices, without the private configuration.
MAC_INPUTS_SHA256 = "1cfc115eaece3519cd92d90fbd926b513af485c9c0d1c012042694abb16d5de9"

# The signed-in user runs the engine. Only the Mac helper configures the interface.
OPEN_UTUN = r"""#include <fcntl.h>
#include <sys/select.h>

static const char yqdesk_utun[] __attribute__((used)) = "YQDESK_UTUN_FD_V1";

static int open_tun_darwin(gnb_core_t *gnb_core) {
    if (gnb_core->tun_fd != -1) return -1;
    int fd = dup(STDIN_FILENO);
    if (fd < 0) return -2;
    close(STDIN_FILENO);
    char name[IFNAMSIZ] = {0};
    socklen_t len = sizeof(name);
    if (fd >= FD_SETSIZE || fcntl(fd, F_SETFD, FD_CLOEXEC) < 0 ||
        getsockopt(fd, SYSPROTO_CONTROL, UTUN_OPT_IFNAME, name, &len) != 0 ||
        len < 6 || len > sizeof(name) || name[len - 1] != '\0' ||
        strncmp(name, "utun", 4) || strspn(name + 4, "0123456789") != len - 5 ||
        setenv("GNB_IF_NAME", name, 1) != 0) {
        close(fd);
        return -2;
    }
    memcpy(gnb_core->ifname, name, len);
    memcpy(gnb_core->conf->ifname, name, len);
    gnb_core->tun_fd = fd;
    return 0;
}

"""


def outside_repo(path: Path) -> Path:
    path = path.resolve(strict=True)
    if path == ROOT or ROOT in path.parents:
        raise ValueError("Keep the source archive and temporary files outside YQdesk")
    return path


def extract_sources(archive: Path, work: Path):
    manifest = json.loads((ROOT / "packaging/windows/gnb-win64.json").read_text("utf-8"))
    expected = manifest["opengnb"]["archiveSha256"]
    raw = outside_repo(archive).read_bytes()
    if not isinstance(expected, str) or hashlib.sha256(raw).hexdigest() not in (
            expected.lower(), MAC_INPUTS_SHA256):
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
        if not MAKEFILES.union({"gnb/src/cli/gnb.c", "gnb/src/cli/gnb_ctl.c",
                                "gnb/" + DARWIN_DRIVER}) <= selected.keys():
            raise ValueError("GNB archive is missing Mac build inputs")
        for name, item in selected.items():
            target = work / name[len("gnb/"):]
            target.parent.mkdir(parents=True, exist_ok=True)
            with target.open("xb") as out:
                out.write(package.read(item))


def adapt_utun(work: Path):
    driver = work / DARWIN_DRIVER
    cli = work / "src/cli/gnb.c"
    source = driver.read_text("utf-8")
    main = cli.read_text("utf-8")
    down = "if_down_script(gnb_core);"
    loop = 'exec_loop_script(gnb_core,"if_loop_darwin.sh");'
    if source.count(down) != 1 or main.count(loop) != 1:
        raise ValueError("Unexpected GNB Darwin script hooks")
    # Keep the pinned packet I/O and teardown. Remove interface setup and all three hooks.
    prefix = source[:source.index("static void if_up_script(")]
    init = source[source.index("int init_tun_darwin("):source.index("static void setifmtu(")]
    io_and_close = source[source.index("static int read_tun_darwin("):]
    driver.write_text(prefix + init + OPEN_UTUN + io_and_close.replace(down, ""), "utf-8")
    cli.write_text(main.replace(loop, ""), "utf-8")


def build(archive: Path):
    if sys.platform != "darwin" or os.environ.get("CI") or os.environ.get("GITHUB_ACTIONS"):
        raise ValueError("Run locally on the target Mac, outside CI")
    base = outside_repo(Path(tempfile.gettempdir()))
    with tempfile.TemporaryDirectory(prefix="yqdesk-mac-gnb-", dir=base) as folder:
        work = Path(folder)
        extract_sources(archive, work)
        adapt_utun(work)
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
    parser.add_argument("archive", type=Path, help="Path to the pinned GNB 1.7.0 original or Mac build-input ZIP")
    try:
        build(parser.parse_args().archive.expanduser())
    except (ValueError, KeyError, OSError, zipfile.BadZipFile, subprocess.CalledProcessError) as exc:
        sys.exit(str(exc))
