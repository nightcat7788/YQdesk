#!/usr/bin/env python3
"""Check one authorized macOS GNB overlay peer. Does not configure the tunnel."""
import argparse
import hashlib
import ipaddress
import json
import platform
import re
import secrets
import socket
import subprocess
import time


# Darwin int, host byte order (not the Windows IP_UNICAST_IF setting).
# https://github.com/apple-oss-distributions/xnu/blob/main/bsd/netinet/in.h#L423
IP_BOUND_IF = getattr(socket, "IP_BOUND_IF", 25)
PRIVATE = tuple(map(ipaddress.IPv4Network, ("10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16")))


class ProbeError(Exception):
    """Only fixed reason codes should be included in the public report."""


def identity(local_nonce, peer_nonce):
    def digest(data):
        return hashlib.sha256(data).hexdigest().upper()

    local, peer = digest(local_nonce)[:32], digest(peer_nonce)[:32]
    pair = "".join(sorted((local, peer))).encode("ascii")
    return {"localRunId": local, "peerRunId": peer, "pairId": digest(pair)[:16]}


def exchange(sock, timeout_seconds):
    """Exchange challenges on a UDP socket already connected to the single peer."""
    nonce = secrets.token_hex(16).encode("ascii")
    question = b"YQG1 Q " + nonce
    peer_nonce = confirmed = None
    deadline = time.monotonic() + timeout_seconds
    next_question = next_answer = 0.0
    previous = sock.gettimeout()
    try:
        while True:
            now = time.monotonic()
            if now >= deadline or (confirmed is not None and now - confirmed >= 2.8):
                break
            try:
                if now >= next_question:
                    next_question = now + 0.5
                    sock.send(question)
                sock.settimeout(min(0.1, deadline - now))
                data = sock.recv(128)
            except (socket.timeout, ConnectionRefusedError, ConnectionResetError):
                # ICMP port unreachable can precede the other endpoint's start.
                continue
            challenge = re.fullmatch(rb"YQG1 Q ([0-9a-f]{32})", data)
            if challenge and challenge[1] != nonce and now >= next_answer:
                candidate = challenge[1]
                next_answer = now + 0.25
                try:
                    sock.send(b"YQG1 A " + candidate + b" " + nonce)
                except (ConnectionRefusedError, ConnectionResetError):
                    continue
                if candidate != peer_nonce:
                    peer_nonce, confirmed = candidate, None
            elif peer_nonce and confirmed is None and data == b"YQG1 A " + nonce + b" " + peer_nonce:
                confirmed = time.monotonic()
    finally:
        sock.settimeout(previous)
    if confirmed is None:
        raise ProbeError("exchange-timeout")
    return identity(nonce, peer_nonce)


def make_report(identity, started_ms, finished_ms, failure=None):
    """Produce the same v2 JSON fields as the Windows endpoint."""
    return {
        "schema": "yqdesk.gnb-pair.v2", "overlayVerified": failure is None,
        "pairId": identity.get("pairId"), "localRunId": identity.get("localRunId"),
        "peerRunId": identity.get("peerRunId"),
        "startedUnixMs": started_ms, "finishedUnixMs": finished_ms,
        "servicePeer": "unknown", "serviceSampleUnixMs": None,
        "underlayDirectVerified": False, "failure": failure,
    }


def validate_addresses(local, peer):
    for value in (local, peer):
        try:
            ip = ipaddress.IPv4Address(value)
        except ValueError:
            raise ProbeError("invalid-address") from None
        if str(ip) != value or not any(ip in net for net in PRIVATE):
            raise ProbeError("invalid-address")
    if local == peer:
        raise ProbeError("invalid-address")


def read_network(*command):
    # Only absolute, read-only system commands. Never emit network inventory.
    return subprocess.run(command, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                          check=True, timeout=5, encoding="utf-8", errors="replace").stdout


def select_interface(local, peer, alias):
    owners = []
    current = None
    for line in read_network("/sbin/ifconfig", "-a").splitlines():
        if line and not line[0].isspace():
            current = re.match(r"^([^:\s]+):\s+flags=[^<]*<([^>]*)>", line)
        addr = re.match(r"^\s+inet\s+(\S+)", line)
        if not addr:
            continue
        # In "inet local --> remote", only the first address belongs here.
        if addr[1] == peer:
            raise ProbeError("peer-is-local")
        if addr[1] == local:
            owners.append(current)
    if len(owners) != 1 or not owners[0]:
        raise ProbeError("address-mismatch")
    name, flags = owners[0].groups()
    if not re.fullmatch(r"(?:utun|tun)[0-9]+", name) or (alias and name != alias):
        raise ProbeError("adapter-mismatch")
    if not {"UP", "RUNNING", "POINTOPOINT"}.issubset(flags.split(",")):
        raise ProbeError("adapter-mismatch")

    route = read_network("/sbin/route", "-n", "get", "-inet", peer)
    fields = re.findall(r"^\s*interface:\s*(\S+)", route, re.MULTILINE)
    destinations = re.findall(r"^\s*destination:\s*(\S+)", route, re.MULTILINE)
    route_flags = re.search(r"^\s*flags:\s*<([^>]*)>", route, re.MULTILINE)
    flags = set(route_flags[1].split(",")) if route_flags else set()
    if (fields != [name] or len(destinations) != 1 or destinations[0] in ("default", "0.0.0.0")
            or "UP" not in flags or flags.intersection({"REJECT", "BLACKHOLE", "BROADCAST", "LOCAL"})):
        raise ProbeError("route-mismatch")
    index = socket.if_nametoindex(name)
    if index <= 0:
        raise ProbeError("adapter-mismatch")
    return name, index


def probe(args):
    if platform.system() != "Darwin":
        raise ProbeError("macos-required")
    local, peer = args.local_address, args.peer_address
    validate_addresses(local, peer)
    interface = select_interface(local, peer, args.interface_alias)
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as sock:
        try:
            sock.setsockopt(socket.IPPROTO_IP, IP_BOUND_IF, interface[1])
            sock.bind((local, args.port))
            sock.connect((peer, args.port))
        except OSError:
            raise ProbeError("socket-unavailable") from None
        if (sock.getsockopt(socket.IPPROTO_IP, IP_BOUND_IF) != interface[1] or
                sock.getsockname() != (local, args.port) or sock.getpeername() != (peer, args.port)):
            raise ProbeError("route-mismatch")
        started = time.time_ns() // 1_000_000
        result = exchange(sock, args.timeout_seconds)
    if select_interface(local, peer, args.interface_alias) != interface:
        raise ProbeError("route-mismatch")
    finished = time.time_ns() // 1_000_000
    if finished <= started:
        raise ProbeError("clock-mismatch")
    if finished - started > 90_000:
        raise ProbeError("exchange-timeout")
    return make_report(result, started, finished)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--local-address", required=True)
    parser.add_argument("--peer-address", required=True)
    parser.add_argument("--interface-alias")
    parser.add_argument("--port", type=int, default=49372)
    parser.add_argument("--timeout-seconds", type=int, default=30)
    parser.add_argument("--report-path", required=True)
    args = parser.parse_args(argv)
    if not 1024 <= args.port <= 65535 or not 5 <= args.timeout_seconds <= 90:
        parser.error("port must be 1024..65535 and timeout must be 5..90 seconds")
    try:
        with open(args.report_path, "x", encoding="utf-8") as target:
            try:
                report = probe(args)
            except ProbeError as error:
                report = make_report({}, None, None, str(error))
            except (OSError, subprocess.SubprocessError):
                report = make_report({}, None, None, "network-check-failed")
            target.write(json.dumps(report, separators=(",", ":")))
    except OSError:
        report = make_report({}, None, None, "report-write-failed")
    print(json.dumps(report, separators=(",", ":")))
    return 0 if report["overlayVerified"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
