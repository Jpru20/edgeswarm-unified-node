"""Bounded numeric transport for one synthetic Mac-owner/Windows-worker run.

No executable/object format, archive extraction, network I/O, secret key, or
plaintext is supported. Digests bind bytes and prevent accidental mixups; they
do not authenticate a worker or attest remote execution. The caller enforces
the one-shot owner decryption workflow.
"""

from __future__ import annotations

from collections.abc import Mapping
import hashlib
import hmac
import json
import math
import os
from pathlib import Path
import stat
import struct
import tempfile
import uuid


MAGIC = b"SG-FHE-BUNDLE-1\n"
MAX_HEADER_BYTES = 8192
CHUNK_BYTES = 1024 * 1024
PROTOCOL = "swarm.guardian.numeric-handoff.v1"
PARAMETER_PROFILE = "nufhe-0.0.3-default-ntt-research"
CIRCUIT_SHA256 = "30411e1b3de74070e302ad2fae243fc893d8d2b30be027b1ae7aff9c5eac2bbb"
PUBLIC_VECTOR = [3, 5]
REQUEST_SCHEMA = {
    "cloud.bk_coeff": ("<u8", (500, 2, 2, 2, 1024)),
    "cloud.bk_variances": ("<f4", (500, 2, 2)),
    "cloud.ks_a": ("<i4", (1024, 8, 4, 500)),
    "cloud.ks_b": ("<i4", (1024, 8, 4)),
    "cloud.ks_variances": ("<f4", (1024, 8, 4)),
    "weights.a": ("<i4", (2, 2, 4, 500)),
    "weights.b": ("<i4", (2, 2, 4)),
}
RESPONSE_SCHEMA = {
    "result.a": ("<i4", (2, 7, 500)),
    "result.b": ("<i4", (2, 7)),
}
REQUEST_NUMERIC_BYTES = 98_606_208
RESPONSE_NUMERIC_BYTES = 28_056


class WireFormatError(ValueError):
    """The bundle does not match the fixed research transport contract."""


def _require(ok, message):
    if not ok:
        raise WireFormatError(message)


def _schema(kind):
    _require(type(kind) is str and kind in ("request", "response"), "INVALID_BUNDLE_KIND")
    return REQUEST_SCHEMA if kind == "request" else RESPONSE_SCHEMA


def _nbytes(dtype, shape):
    return int(dtype[-1]) * math.prod(shape)


def _run_id(value):
    _require(type(value) is str and len(value) == 36, "INVALID_RUN_ID")
    try:
        parsed = uuid.UUID(value)
    except (ValueError, AttributeError) as error:
        raise WireFormatError("INVALID_RUN_ID") from error
    _require(parsed.version == 4 and parsed.variant == uuid.RFC_4122 and str(parsed) == value,
             "CANONICAL_UUID4_RUN_ID_REQUIRED")
    return value


def _digest(value):
    _require(type(value) is str and len(value) == 64 and
             all(c in "0123456789abcdef" for c in value), "INVALID_SHA256")
    return value


def _canonical(header):
    return json.dumps(header, sort_keys=True, separators=(",", ":"),
                      ensure_ascii=True, allow_nan=False).encode("ascii")


def _pairs(pairs):
    result = {}
    for key, value in pairs:
        _require(key not in result, "DUPLICATE_JSON_FIELD")
        result[key] = value
    return result


def _no_float(value):
    raise WireFormatError("NONINTEGER_JSON_NUMBER_REJECTED")


def _decode_header(raw):
    try:
        header = json.loads(raw.decode("ascii"), object_pairs_hook=_pairs,
                            parse_float=_no_float, parse_constant=_no_float)
    except (UnicodeError, ValueError, RecursionError) as error:
        raise WireFormatError("INVALID_JSON_HEADER") from error
    _require(type(header) is dict, "JSON_HEADER_MUST_BE_OBJECT")
    try:
        canonical = _canonical(header)
    except (ValueError, RecursionError) as error:
        raise WireFormatError("INVALID_JSON_HEADER") from error
    _require(raw == canonical, "NONCANONICAL_JSON_HEADER")
    return header


def _validate_header(header, kind, expected_run_id=None, expected_request_sha256=None):
    schema = _schema(kind)
    fields = {"protocol", "kind", "run_id", "parameter_profile", "circuit_sha256",
              "public_vector", "arrays"}
    if kind == "response":
        fields.add("request_sha256")
    _require(set(header) == fields, "UNEXPECTED_HEADER_FIELDS")
    _require(header["protocol"] == PROTOCOL and header["kind"] == kind and
             header["parameter_profile"] == PARAMETER_PROFILE and
             header["circuit_sha256"] == CIRCUIT_SHA256, "PROTOCOL_OR_PROFILE_MISMATCH")
    _run_id(header["run_id"])
    if expected_run_id is not None:
        _require(header["run_id"] == _run_id(expected_run_id), "RUN_ID_MISMATCH")
    vector = header["public_vector"]
    _require(type(vector) is list and all(type(v) is int for v in vector) and
             vector == PUBLIC_VECTOR, "PUBLIC_VECTOR_MISMATCH")
    if kind == "response":
        _digest(header["request_sha256"])
        if expected_request_sha256 is not None:
            _require(hmac.compare_digest(header["request_sha256"], _digest(expected_request_sha256)),
                     "REQUEST_DIGEST_MISMATCH")
    else:
        _require(expected_request_sha256 is None, "REQUEST_BINDING_ONLY_APPLIES_TO_RESPONSE")
    entries = header["arrays"]
    _require(type(entries) is list and len(entries) == len(schema), "ARRAY_COUNT_MISMATCH")
    for entry, (name, (dtype, shape)) in zip(entries, schema.items()):
        _require(type(entry) is dict and
                 set(entry) == {"name", "dtype", "shape", "nbytes", "sha256"},
                 "UNEXPECTED_ARRAY_METADATA_FIELDS")
        _require(entry["name"] == name and entry["dtype"] == dtype and
                 type(entry["shape"]) is list and
                 all(type(v) is int for v in entry["shape"]) and
                 entry["shape"] == list(shape) and type(entry["nbytes"]) is int and
                 entry["nbytes"] == _nbytes(dtype, shape), "ARRAY_SCHEMA_MISMATCH")
        _digest(entry["sha256"])


def _validate_variance(np, name, array):
    if array.dtype.kind == "f":
        _require(bool(np.isfinite(array).all()) and bool((array >= 0).all()) and
                 bool((array <= 1).all()), "INVALID_VARIANCE_METADATA=" + name)


def _numpy():
    import numpy as np
    return np


def _regular_reader(path):
    """Open once and reject links/nonregular files before any substantial read."""
    before = path.lstat()
    _require(stat.S_ISREG(before.st_mode), "REGULAR_NON_SYMLINK_FILE_REQUIRED")
    flags = (os.O_RDONLY | getattr(os, "O_BINARY", 0) | getattr(os, "O_NOFOLLOW", 0) |
             getattr(os, "O_NONBLOCK", 0))
    fd = os.open(str(path), flags)
    try:
        opened = os.fstat(fd)
        _require(stat.S_ISREG(opened.st_mode) and before.st_dev == opened.st_dev and
                 before.st_ino == opened.st_ino, "FILE_CHANGED_DURING_OPEN")
        return os.fdopen(fd, "rb"), opened
    except BaseException:
        os.close(fd)
        raise


def read_bundle(path, kind, expected_sha256=None, expected_run_id=None,
                expected_request_sha256=None):
    """Read exact allowlisted arrays; return (header, arrays, whole-file SHA256).

    All array shapes and sizes come from this module, never from untrusted input.
    Bytes are read once into owned arrays, and hashed from those same reads.
    """
    schema = _schema(kind)
    if expected_sha256 is not None:
        _digest(expected_sha256)
    numeric_bytes = sum(_nbytes(dtype, shape) for dtype, shape in schema.values())
    stream, original = _regular_reader(Path(path))
    with stream:
        prefix_bytes = len(MAGIC) + 4
        _require(prefix_bytes + 1 + numeric_bytes <= original.st_size <=
                 prefix_bytes + MAX_HEADER_BYTES + numeric_bytes, "FILE_SIZE_OUTSIDE_FIXED_BOUNDS")
        prefix = stream.read(prefix_bytes)
        _require(len(prefix) == prefix_bytes and prefix[:len(MAGIC)] == MAGIC, "INVALID_MAGIC")
        header_size = struct.unpack(">I", prefix[len(MAGIC):])[0]
        _require(1 <= header_size <= MAX_HEADER_BYTES, "HEADER_SIZE_LIMIT")
        _require(original.st_size == prefix_bytes + header_size + numeric_bytes,
                 "EXACT_FILE_SIZE_MISMATCH")
        raw_header = stream.read(header_size)
        _require(len(raw_header) == header_size, "TRUNCATED_HEADER")
        header = _decode_header(raw_header)
        _validate_header(header, kind, expected_run_id, expected_request_sha256)
        whole = hashlib.sha256(prefix + raw_header)
        np = _numpy()
        arrays = {}
        for entry, (name, (dtype, shape)) in zip(header["arrays"], schema.items()):
            array = np.empty(shape, dtype=np.dtype(dtype), order="C")
            view = memoryview(array).cast("B")
            item_hash = hashlib.sha256()
            offset = 0
            while offset < len(view):
                chunk = view[offset:min(offset + CHUNK_BYTES, len(view))]
                count = stream.readinto(chunk)
                _require(count is not None and count > 0, "TRUNCATED_ARRAY=" + name)
                actual = chunk[:count]
                whole.update(actual)
                item_hash.update(actual)
                offset += count
            _require(hmac.compare_digest(item_hash.hexdigest(), entry["sha256"]),
                     "ARRAY_DIGEST_MISMATCH=" + name)
            _validate_variance(np, name, array)
            arrays[name] = array
        _require(stream.read(1) == b"", "TRAILING_DATA_REJECTED")
        after = os.fstat(stream.fileno())
        _require(after.st_size == original.st_size and after.st_mtime_ns == original.st_mtime_ns,
                 "FILE_CHANGED_DURING_READ")
        digest = whole.hexdigest()
        if expected_sha256 is not None:
            _require(hmac.compare_digest(digest, expected_sha256), "BUNDLE_DIGEST_MISMATCH")
        return header, arrays, digest


def write_bundle(path, kind, run_id, arrays, request_sha256=None):
    """Write one new complete bundle atomically without overwriting an old file.

    POSIX output directories must already be private (mode0700 or narrower).
    No directory permissions are changed. The temporary/final file is mode0600
    on POSIX. Windows access control is inherited from the caller's directory.
    """
    schema = _schema(kind)
    _run_id(run_id)
    _require(isinstance(arrays, Mapping) and set(arrays) == set(schema), "UNEXPECTED_ARRAY_FIELDS")
    if kind == "response":
        _digest(request_sha256)
    else:
        _require(request_sha256 is None, "REQUEST_MUST_NOT_BIND_ANOTHER_REQUEST")
    np = _numpy()
    packed = {}
    entries = []
    for name, (dtype, shape) in schema.items():
        array = arrays[name]
        target = np.dtype(dtype)
        _require(isinstance(array, np.ndarray) and array.shape == shape and
                 array.dtype.kind == target.kind and array.dtype.itemsize == target.itemsize,
                 "ARRAY_SCHEMA_MISMATCH=" + name)
        # A big-endian source is converted numerically, not reinterpreted.
        array = np.ascontiguousarray(array, dtype=target)
        _validate_variance(np, name, array)
        packed[name] = array
        entries.append({"name": name, "dtype": dtype, "shape": list(shape),
                        "nbytes": _nbytes(dtype, shape),
                        "sha256": hashlib.sha256(memoryview(array).cast("B")).hexdigest()})
    header = {"protocol": PROTOCOL, "kind": kind, "run_id": run_id,
              "parameter_profile": PARAMETER_PROFILE, "circuit_sha256": CIRCUIT_SHA256,
              "public_vector": PUBLIC_VECTOR.copy(), "arrays": entries}
    if kind == "response":
        header["request_sha256"] = request_sha256
    _validate_header(header, kind)
    raw_header = _canonical(header)
    _require(len(raw_header) <= MAX_HEADER_BYTES, "HEADER_SIZE_LIMIT")
    prefix = MAGIC + struct.pack(">I", len(raw_header))
    destination = Path(path).absolute()
    parent = destination.parent
    parent_stat = parent.lstat()
    _require(stat.S_ISDIR(parent_stat.st_mode), "EXISTING_NON_SYMLINK_PARENT_REQUIRED")
    if os.name == "posix":
        _require(parent_stat.st_mode & 0o077 == 0, "PRIVATE_OUTPUT_DIRECTORY_REQUIRED")
    _require(not os.path.lexists(str(destination)), "DESTINATION_ALREADY_EXISTS")
    fd, temporary_name = tempfile.mkstemp(prefix=".guardian-wire-", suffix=".partial", dir=str(parent))
    temporary = Path(temporary_name)
    whole = hashlib.sha256()
    size = 0
    try:
        with os.fdopen(fd, "wb") as stream:
            for value in (prefix, raw_header):
                stream.write(value)
                whole.update(value)
                size += len(value)
            for array in packed.values():
                view = memoryview(array).cast("B")
                for start in range(0, len(view), CHUNK_BYTES):
                    chunk = view[start:start + CHUNK_BYTES]
                    stream.write(chunk)
                    whole.update(chunk)
                    size += len(chunk)
            stream.flush()
            os.fsync(stream.fileno())
        # link() atomically creates a new name and fails if it already exists.
        # Both files share this freshly created private directory/filesystem.
        os.link(str(temporary), str(destination), follow_symlinks=False)
        temporary.unlink()
    except BaseException:
        try:
            temporary.unlink()
        except FileNotFoundError:
            pass
        raise
    return {"sha256": whole.hexdigest(), "bytes": size, "header": header}
