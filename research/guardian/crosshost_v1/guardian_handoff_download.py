#!/usr/bin/env python3
"""Download hash-pinned handoff code into a fresh research directory.

Run with the already-qualified Mac or Windows research virtual environment.
Only code is downloaded from GitHub. No research request/response or secret is
uploaded. --prepare-only downloads without generating keys or running a worker.
"""
import argparse
import hashlib
import os
from pathlib import Path
import platform
import re
import subprocess
import sys
import tempfile

PAYLOAD_COMMIT = "02bcb957cc8c0c1bfd641462b6dd1f9b3ef345fc"
BASE_URL = ("https://raw.githubusercontent.com/Jpru20/edgeswarm-unified-node/"
            + PAYLOAD_COMMIT + "/research/guardian/crosshost_v1/")
FILES = [
    ("guardian_fhe_circuit.py", 17128, "10a00c9c32a2d3a9b09339b09933d33ecf0826381593fc6b2da3a9d542a79f5e"),
    ("guardian_handoff_wire.py", 13011, "44963391c2a0d5307de6b48cef7e78cd92d4ebaaa93bc467e05afc2de704ed70"),
    ("guardian_macos_handoff.py", 14572, "1bd4ec0cb2b0eb2eacc02d3b68b70e51a256effe0d36341161153180e7728b28"),
    ("guardian_nufhe_backend.py", 29935, "f8c7d2010b54db0a10beaace7680bc3bf72d421c0728297d823d96d147fe52ce"),
    ("guardian_opencl_codegen.py", 13359, "a85b43822b10d3168d8330eaf42bcce703ca3240eaad59489f26a7145deecf16"),
    ("guardian_windows_handoff.py", 16371, "8c0004eec33bd1fa7f6ace1e6ae83f3d8b9a82d39a3684220c629423512c448b"),
]


def require(ok, message):
    if not ok:
        raise RuntimeError(message)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--role", choices=("owner", "worker"), required=True)
    parser.add_argument("--prepare-only", action="store_true")
    parser.add_argument("--request", type=Path)
    parser.add_argument("--request-sha256")
    args = parser.parse_args()
    require(sys.flags.isolated and sys.flags.dont_write_bytecode,
            "RUN_WITH_PYTHON_MINUS_B_MINUS_I")
    require(sys.prefix != sys.base_prefix, "EXISTING_RESEARCH_VENV_REQUIRED")
    if args.role == "owner":
        require(sys.platform == "darwin" and platform.machine() == "arm64"
                and sys.version_info[:2] == (3, 9), "QUALIFIED_MAC_OWNER_RUNTIME_REQUIRED")
        require(args.request is None and args.request_sha256 is None, "OWNER_DOES_NOT_ACCEPT_REQUEST_INPUT")
        curl = Path("/usr/bin/curl")
        entry = "guardian_macos_handoff.py"
    else:
        require(sys.platform == "win32" and sys.maxsize > 2**32
                and sys.version_info[:2] == (3, 12), "QUALIFIED_WINDOWS_WORKER_RUNTIME_REQUIRED")
        curl = Path(os.environ.get("SystemRoot", "C:\\Windows")) / "System32" / "curl.exe"
        entry = "guardian_windows_handoff.py"
        if not args.prepare_only:
            require(args.request is not None and args.request.is_file(), "LOCAL_REQUEST_FILE_REQUIRED")
            require(args.request_sha256 is not None and
                    re.fullmatch(r"[0-9A-Fa-f]{64}", args.request_sha256) is not None,
                    "REQUEST_SHA256_FROM_MAC_REQUIRED")
    require(curl.is_file(), "SYSTEM_CURL_NOT_FOUND")
    if os.name == "posix":
        os.umask(0o077)
    base = Path.home() / "swarm-guardian-research"
    base.mkdir(exist_ok=True)
    kit = Path(tempfile.mkdtemp(prefix="crosshost_code_", dir=str(base)))
    print("KIT_DIR=" + str(kit), flush=True)
    print("CODE_COMMIT=" + PAYLOAD_COMMIT, flush=True)
    for name, size, expected in FILES:
        destination = kit / name
        print("DOWNLOAD=" + name, flush=True)
        subprocess.run([str(curl), "-q", "--fail", "--location", "--silent", "--show-error",
                        "--proto", "=https", "--proto-redir", "=https",
                        "--connect-timeout", "15", "--max-time", "90",
                        "--max-filesize", "1048576", "--output", str(destination),
                        BASE_URL + name], check=True, timeout=100)
        with destination.open("rb") as handle:
            data = handle.read(size + 1)
        require(len(data) == size and hashlib.sha256(data).hexdigest() == expected,
                "CODE_SIZE_OR_SHA256_MISMATCH=" + name)
    print("HANDOFF_KIT_STATUS=DOWNLOADED_AND_HASH_VERIFIED", flush=True)
    print("PYTHON_EXE=" + sys.executable, flush=True)
    print("ENTRY_SCRIPT=" + str(kit / entry), flush=True)
    if args.prepare_only:
        print("FHE_KEYS_CREATED=false", flush=True)
        print("FHE_SESSION_STARTED=false", flush=True)
        return 0
    command = [sys.executable, "-B", "-I", str(kit / entry)]
    if args.role == "worker":
        command.extend(["--request", str(args.request.absolute()),
                        "--request-sha256", args.request_sha256.lower()])
    sys.stdout.flush()
    sys.stderr.flush()
    os.execv(sys.executable, command)


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except Exception as error:
        print("HANDOFF_DOWNLOAD_STATUS=FAILED", flush=True)
        print("ERROR=" + type(error).__name__ + ": " + str(error), flush=True)
        raise SystemExit(2)
