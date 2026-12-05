#!/usr/bin/env python3
"""Bounded public macOS OpenCL/Python inventory; no FHE or device execution.

Uses only Python's standard library and Apple's existing OpenCL framework.
Only four public enumeration/property APIs are bound. No context, queue, kernel,
buffer, key or ciphertext is created. Capability data does not qualify the owner
backend; absence of device FP64 alone is not an owner compatibility decision.
"""

import argparse
import ctypes as C
import hashlib
from importlib import metadata
import json
import os
from pathlib import Path
import platform
import subprocess
import sys
import tempfile
import time

FRAMEWORK = "/System/Library/Frameworks/OpenCL.framework/OpenCL"
DEADLINE_SECONDS = 30
MAX_PLATFORMS, MAX_DEVICES, MAX_STRING_BYTES = 16, 64, 16384
MAX_REPORT_BYTES = 16 * 1024 * 1024
PACKAGES = ("numpy", "reikna", "nufhe", "pyopencl", "pytools", "mako",
            "markupsafe", "platformdirs", "funcsigs")
I32, U32, U64, SIZE, HANDLE = C.c_int32, C.c_uint32, C.c_uint64, C.c_size_t, C.c_void_p
ALL_DEVICES, CPU_DEVICE, GPU_DEVICE = 0xFFFFFFFF, 2, 4
# Scalar types and constants checked against Khronos OpenCL-Headers/CL/cl.h
# and CL/cl_platform.h. OpenCL cl_bool is uint32; bitfields are uint64.
STRINGS = {"name": 0x102B, "vendor": 0x102C, "driver_version": 0x102D,
           "profile": 0x102E, "device_version": 0x102F, "extensions": 0x1030,
           "opencl_c_version": 0x103D}
SCALARS = {"device_type_bits": (0x1000, U64), "vendor_id": (0x1001, U32),
           "compute_units": (0x1002, U32), "maximum_workgroup_size": (0x1004, SIZE),
           "maximum_allocation_bytes": (0x1010, U64), "global_memory_bytes": (0x101F, U64),
           "local_memory_bytes": (0x1023, U64), "available": (0x1027, U32),
           "compiler_available": (0x1028, U32), "double_fp_config": (0x1032, U64)}


class QueryError(RuntimeError):
    pass


def bind_api(lib):
    signatures = {
        "clGetPlatformIDs": [U32, C.POINTER(HANDLE), C.POINTER(U32)],
        "clGetDeviceIDs": [HANDLE, U64, U32, C.POINTER(HANDLE), C.POINTER(U32)],
        "clGetPlatformInfo": [HANDLE, U32, SIZE, C.c_void_p, C.POINTER(SIZE)],
        "clGetDeviceInfo": [HANDLE, U32, SIZE, C.c_void_p, C.POINTER(SIZE)],
    }
    for name, arguments in signatures.items():
        function = getattr(lib, name)
        function.argtypes, function.restype = arguments, I32
    return lib


def enumerate_ids(function, prefix, limit, empty_status):
    count = U32()
    status = int(function(*(prefix + (0, None, C.byref(count)))))
    if status == empty_status:
        return []
    if status:
        raise QueryError("ENUMERATION_STATUS=" + str(status))
    if count.value > limit:
        raise QueryError("ENUMERATION_COUNT_EXCEEDS_BOUND=" + str(count.value))
    if count.value == 0:
        return []
    allocated = count.value
    values = (HANDLE * allocated)()
    status = int(function(*(prefix + (allocated, values, C.byref(count)))))
    if status:
        raise QueryError("ENUMERATION_FETCH_STATUS=" + str(status))
    if count.value > allocated:
        raise QueryError("ENUMERATION_CHANGED_DURING_QUERY")
    selected = list(values)[:count.value]
    if any(value is None for value in selected) or len(set(selected)) != len(selected):
        raise QueryError("NULL_OR_DUPLICATED_ENUMERATION_HANDLE")
    return selected


def string_info(function, handle, field):
    size = SIZE()
    status = int(function(handle, field, 0, None, C.byref(size)))
    if status:
        raise QueryError("STRING_SIZE_STATUS=" + str(status))
    if not 1 <= size.value <= MAX_STRING_BYTES:
        raise QueryError("STRING_SIZE_OUT_OF_BOUNDS=" + str(size.value))
    capacity = size.value
    value = C.create_string_buffer(capacity)
    status = int(function(handle, field, capacity, value, C.byref(size)))
    if status:
        raise QueryError("STRING_FETCH_STATUS=" + str(status))
    if not 1 <= size.value <= capacity or value.raw[size.value - 1] != 0:
        raise QueryError("INVALID_STRING_LENGTH_OR_TERMINATOR")
    return value.raw[:size.value - 1].decode("utf-8", errors="replace")


def scalar_info(function, handle, field, scalar):
    value, size = scalar(), SIZE()
    expected = C.sizeof(value)
    status = int(function(handle, field, expected, C.byref(value), C.byref(size)))
    if status:
        raise QueryError("SCALAR_STATUS=" + str(status))
    if size.value != expected:
        raise QueryError("SCALAR_SIZE_MISMATCH=" + str(size.value))
    return int(value.value)


def capture_field(record, errors, name, operation):
    try:
        record[name] = operation()
    except QueryError as error:
        record[name] = None
        errors[name] = str(error)


def query_opencl(lib):
    api = bind_api(lib)
    platforms = enumerate_ids(api.clGetPlatformIDs, (), MAX_PLATFORMS, -1001)
    output = {"platforms": [], "devices": [], "enumeration_errors": []}
    total = 0
    for pi, handle in enumerate(platforms):
        record = {"platform_index": pi, "query_errors": {}}
        for name, field in (("name", 0x0902), ("vendor", 0x0903), ("version", 0x0901)):
            capture_field(record, record["query_errors"], name,
                          lambda f=field: string_info(api.clGetPlatformInfo, handle, f))
        output["platforms"].append(record)
        try:
            devices = enumerate_ids(api.clGetDeviceIDs, (handle, ALL_DEVICES), MAX_DEVICES - total, -1)
        except QueryError as error:
            output["enumeration_errors"].append({"platform_index": pi, "detail": str(error)})
            continue
        total += len(devices)
        for di, device in enumerate(devices):
            item = {"platform_index": pi, "device_index": di, "query_errors": {}}
            for name, field in STRINGS.items():
                capture_field(item, item["query_errors"], name,
                              lambda f=field: string_info(api.clGetDeviceInfo, device, f))
            for name, (field, scalar) in SCALARS.items():
                capture_field(item, item["query_errors"], name,
                              lambda f=field, t=scalar: scalar_info(api.clGetDeviceInfo, device, f, t))
            for name in ("available", "compiler_available"):
                if item[name] not in (0, 1, None):
                    item["query_errors"][name] = "INVALID_OPENCL_BOOLEAN"
                    item[name] = None
                elif item[name] is not None:
                    item[name] = bool(item[name])
            bits = item["device_type_bits"]
            item["is_gpu"] = None if bits is None else bool(bits & GPU_DEVICE)
            item["is_cpu"] = None if bits is None else bool(bits & CPU_DEVICE)
            extensions = item.pop("extensions")
            item["fp64_extension_names"] = None if extensions is None else [
                name for name in ("cl_khr_fp64", "cl_amd_fp64") if name in extensions.split()]
            item["fp64_advertised"] = None if item["double_fp_config"] is None else bool(item["double_fp_config"])
            item["identity_scope"] = "PUBLIC_DRIVER_REPORTED_NOT_ATTESTED"
            output["devices"].append(item)
    return output


def existing_python_candidates():
    paths = [sys.executable, "/usr/bin/python3", "/opt/homebrew/bin/python3", "/usr/local/bin/python3"]
    for version in ("3.11", "3.12"):
        paths.append("/Library/Frameworks/Python.framework/Versions/" + version + "/bin/python3")
        paths.append("/opt/homebrew/opt/python@" + version + "/bin/python" + version)
    found = []
    for name in dict.fromkeys(paths):
        path = Path(name)
        try:
            if path.is_file():
                found.append({"path": str(path), "resolved_path": str(path.resolve()),
                              "executable_bit_present": os.access(str(path), os.X_OK),
                              "inspection": "FILESYSTEM_METADATA_ONLY; NOT_EXECUTED"})
        except OSError:
            found.append({"path": str(path), "inspection": "FILESYSTEM_METADATA_UNAVAILABLE"})
    return found


def query_child():
    report = {"schema": "swarm.guardian.macos-owner-public-preflight.v1",
              "result": "FAILED_OR_UNAVAILABLE", "framework": FRAMEWORK,
              "platforms": [], "devices": [], "enumeration_errors": [],
              "owner_backend_qualified": False, "fhe_keys_created": False,
              "opencl_context_created": False, "kernels_executed": False,
              "packages_installed": False, "network_requested": False,
              "gpu_execution_attested": False,
              "fp64_interpretation": "CAPABILITY_ONLY_NOT_AN_OWNER_COMPATIBILITY_GATE"}
    try:
        if sys.platform != "darwin" or C.sizeof(HANDLE) != 8:
            raise RuntimeError("MACOS_64_BIT_PYTHON_REQUIRED")
        report["python"] = {"executable": sys.executable, "version": platform.python_version(),
                            "implementation": platform.python_implementation(),
                            "process_machine": platform.machine(), "pointer_bits": 8 * C.sizeof(HANDLE)}
        report["macos_version"] = platform.mac_ver()[0]
        report["existing_python_candidates"] = existing_python_candidates()
        versions = {}
        for name in PACKAGES:
            try:
                versions[name] = metadata.version(name)[:256]
            except metadata.PackageNotFoundError:
                versions[name] = None
        report["installed_package_metadata"] = versions
        report.update(query_opencl(C.CDLL(FRAMEWORK)))
        partial = (bool(report["enumeration_errors"])
                   or any(item["query_errors"] for item in report["platforms"] + report["devices"]))
        report["result"] = "PUBLIC_CAPABILITY_QUERY_PARTIAL" if partial else "PUBLIC_CAPABILITY_QUERY_FINISHED"
    except Exception as error:
        report["error"] = {"type": type(error).__name__, "message": str(error)[:2048]}
    return report


def run_parent():
    if sys.platform != "darwin" or C.sizeof(HANDLE) != 8:
        raise RuntimeError("Run this public inventory on the Mac with a 64-bit Python 3 interpreter")
    source = Path(__file__).resolve()
    base = Path.home() / "swarm-guardian-research"
    base.mkdir(parents=True, exist_ok=True)
    run = Path(tempfile.mkdtemp(prefix="mac_owner_preflight_", dir=str(base)))
    print("RUN_DIR=" + str(run), flush=True)
    started = time.monotonic()
    environment = {key: value for key, value in os.environ.items()
                   if not key.upper().startswith(("PYTHON", "PIP_", "VIRTUAL_ENV"))}
    code = None
    try:
        child = subprocess.run([sys.executable, "-B", "-I", str(source), "--query-child"],
                               cwd=str(run), env=environment, capture_output=True, timeout=DEADLINE_SECONDS)
        code = child.returncode
        if code != 0 or len(child.stdout) > MAX_REPORT_BYTES:
            raise RuntimeError("CHILD_EXIT_OR_OUTPUT_LIMIT; EXIT=" + str(code))
        report = json.loads(child.stdout)
        if type(report) is not dict or report.get("schema") != "swarm.guardian.macos-owner-public-preflight.v1":
            raise ValueError("UNEXPECTED_CHILD_REPORT")
    except (Exception, KeyboardInterrupt) as error:
        report = {"schema": "swarm.guardian.macos-owner-public-preflight.v1",
                  "result": "FAILED_OR_UNAVAILABLE",
                  "error": {"type": type(error).__name__, "message": str(error)[:2048]},
                  "owner_backend_qualified": False, "fhe_keys_created": False,
                  "opencl_context_created": False, "kernels_executed": False,
                  "packages_installed": False, "network_requested": False}
    report.update({"child_exit": code, "deadline_seconds": DEADLINE_SECONDS,
                   "elapsed_seconds": round(time.monotonic() - started, 6),
                   "source_sha256": hashlib.sha256(source.read_bytes()).hexdigest(),
                   "scope": "PUBLIC_METADATA_ONLY; OWNER_ENCRYPTION_AND_DECRYPTION_UNTESTED"})
    result_path = run / "owner_preflight.json"
    with result_path.open("x", encoding="utf-8") as handle:
        json.dump(report, handle, indent=2, sort_keys=True, allow_nan=False)
        handle.write("\n")
    summary = {"RESULT": report["result"], "PYTHON": report.get("python"),
               "MACOS_VERSION": report.get("macos_version"),
               "EXISTING_PYTHON_CANDIDATES": report.get("existing_python_candidates"),
               "EXISTING_PACKAGE_VERSIONS": report.get("installed_package_metadata"),
               "DEVICES": report.get("devices", []), "ERROR": report.get("error"),
               "ENUMERATION_ERRORS": report.get("enumeration_errors", []),
               "OWNER_BACKEND_QUALIFIED": False, "FHE_KEYS_CREATED": False,
               "RESULT_JSON": str(result_path)}
    print(json.dumps(summary, indent=2, sort_keys=True, allow_nan=False), flush=True)
    return 0 if report["result"].startswith("PUBLIC_CAPABILITY_QUERY_") else 2


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--query-child", action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_args()
    if args.query_child:
        print(json.dumps(query_child(), sort_keys=True, allow_nan=False))
        return 0
    return run_parent()


if __name__ == "__main__":
    raise SystemExit(main())
