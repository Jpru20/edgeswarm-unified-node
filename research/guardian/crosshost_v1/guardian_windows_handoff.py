#!/usr/bin/env python3
"""Evaluate one synthetic Mac-owner request on the existing Windows GPU.

Only the bounded evaluation-key and ciphertext wire format is accepted. This
program has no secret-key, plaintext-weight, key-generation or decryption input.
It does not install dependencies, contact a network service, or attest the host.
The returned ciphertext still requires the Mac owner's independent comparison.
"""

from __future__ import annotations

import argparse
import importlib
import json
import os
from pathlib import Path
import re
import struct
import subprocess
import sys
import sysconfig
import tempfile
import time


# Isolated Python deliberately omits the script directory from sys.path.
# The download launcher verifies this directory's fixed source files first.
KIT = Path(__file__).resolve().parent
if str(KIT) not in sys.path:
    sys.path.insert(0, str(KIT))

TIME_LIMIT_SECONDS = 1800
HEARTBEAT_SECONDS = 15
PASS_RESULT = "PASS_ENCRYPTED_RESPONSE_PREPARED"
EXPECTED_DEVICE_NAME = "gfx1035"
EXPECTED_VENDOR_ID = 4098
MAX_JSON_BYTES = 1024 * 1024
EXPECTED_CIRCUIT_SHA256 = "30411e1b3de74070e302ad2fae243fc893d8d2b30be027b1ae7aff9c5eac2bbb"


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def digest_argument(value):
    if not isinstance(value, str) or re.fullmatch(r"[0-9a-fA-F]{64}", value) is None:
        raise argparse.ArgumentTypeError("A 64-character SHA256 from the Mac owner is required")
    return value.lower()


def require_runtime():
    require(sys.platform == "win32" and sysconfig.get_platform() == "win-amd64"
            and struct.calcsize("P") == 8 and sys.version_info[:2] == (3, 12),
            "EXISTING_WINDOWS_X64_CPYTHON_3_12_REQUIRED")
    require(sys.prefix != sys.base_prefix, "EXISTING_ISOLATED_RESEARCH_ENVIRONMENT_REQUIRED")


def write_json(path, value):
    with Path(path).open("x", encoding="utf-8", newline="\n") as handle:
        json.dump(value, handle, indent=2, sort_keys=True, allow_nan=False)
        handle.write("\n")


def read_json(path):
    path = Path(path)
    require(not path.is_symlink() and path.is_file(), "INVALID_RESULT_JSON_FILE")
    with path.open("rb") as handle:
        data = handle.read(MAX_JSON_BYTES + 1)
    require(len(data) <= MAX_JSON_BYTES, "RESULT_JSON_SIZE_LIMIT")

    def unique(pairs):
        value = {}
        for key, item in pairs:
            require(key not in value, "DUPLICATE_RESULT_JSON_FIELD")
            value[key] = item
        return value

    value = json.loads(data, object_pairs_hook=unique,
                       parse_constant=lambda value: (_ for _ in ()).throw(ValueError("NONFINITE_JSON")))
    require(type(value) is dict, "RESULT_JSON_OBJECT_REQUIRED")
    return value


def load_wire():
    return importlib.import_module("guardian_handoff_wire")


def load_backend():
    return importlib.import_module("guardian_nufhe_backend")


def select_gpu(backend, deps):
    matches = [record for record in backend.inspect_devices()
               if record.get("name") == EXPECTED_DEVICE_NAME
               and record.get("vendor_id") == EXPECTED_VENDOR_ID
               and record.get("is_gpu") is True and record.get("is_cpu") is False
               and record.get("available") is True and record.get("compiler_available") is True]
    require(len(matches) == 1, "EXACTLY_ONE_AVAILABLE_AMD_GFX1035_GPU_REQUIRED")
    selected = matches[0]
    selector = {"platform_index": selected["platform_index"],
                "device_index": selected["device_index"],
                "expected_name": EXPECTED_DEVICE_NAME, "expected_vendor_id": EXPECTED_VENDOR_ID}
    device, _ = backend._select_device(deps, selector, worker=True)
    # Actual Reikna 0.8.0 API. The evaluator's keyswitch kernel uses double.
    double_config = int(device.double_fp_config)
    dtype_supported = bool(deps["cluda"].ocl_api().DeviceParameters(device)
                           .supports_dtype(deps["np"].float64))
    require(double_config != 0 and dtype_supported, "PINNED_WORKER_KERNEL_REQUIRES_FP64")
    return selector, selected, {"double_fp_config": double_config,
                                "reikna_float64_supported": dtype_supported,
                                "scope": "PUBLIC_DRIVER_REPORTED_NOT_ATTESTED"}


def run_child(request, request_sha256, run):
    """One read, one GPU evaluation, one encrypted response; never decrypt."""
    run = Path(run)
    started = time.monotonic()
    report = {
        "schema": "swarm.guardian.windows-handoff-worker.v1",
        "result": "FAILED_OR_UNAVAILABLE", "stage": "RUNTIME_CHECK",
        "request_sha256": request_sha256, "run_id": None,
        "encrypted_component_evaluated": False, "response": None,
        "secret_key_argument_or_file_accepted": False,
        "secret_key_presence_on_host_attested": False,
        "key_generation_called": False, "decryption_called": False,
        "result_correctness_verified": False, "confidentiality_established": False,
        "host_separation_independently_verified": False, "gpu_execution_attested": False,
        "full_model_inference_tested": False, "worker_cpu_fallback_allowed": False,
        "packages_installed": False, "network_used_by_this_script": False,
        "production_key_release": "DENIED", "error": None,
    }

    def stage(value):
        report["stage"] = value
        print("HANDOFF_STAGE=" + value, flush=True)

    code = 2
    try:
        require_runtime()
        require(run.is_dir() and not run.is_symlink(), "INVALID_CHILD_RUN_DIRECTORY")
        stage("VERIFY_REQUEST_BEFORE_GPU")
        wire = load_wire()
        header, arrays, digest = wire.read_bundle(
            Path(request), "request", expected_sha256=request_sha256)
        require(digest == request_sha256, "REQUEST_SHA256_GATE_FAILED")
        report["run_id"] = header["run_id"]
        report["request_verified"] = True

        stage("PINNED_DEPENDENCY_AND_GPU_CHECK")
        backend = load_backend()
        deps = backend._load_backend()
        report["backend"] = deps["status"]
        selector, selected, fp64 = select_gpu(backend, deps)
        report["selected_device"] = selected
        report["fp64_preflight"] = fp64
        require(backend.build_circuit().manifest()["circuit_sha256"] == EXPECTED_CIRCUIT_SHA256,
                "LOCAL_CIRCUIT_PIN_MISMATCH")
        print("SELECTED_GPU=" + selected["name"], flush=True)
        print("FP64_PREFLIGHT=PASS", flush=True)
        cloud = {name: arrays["cloud." + name] for name in backend.CLOUD_SCHEMA}
        weights = {name: arrays["weights." + name] for name in backend.WEIGHT_SCHEMA}

        stage("GPU_ENCRYPTED_CIRCUIT_EVALUATION")
        encrypted_result, public = backend.evaluate_on_worker(cloud, weights, selector)
        report["encrypted_component_evaluated"] = True
        report["worker_evaluation"] = public
        stage("WRITE_ENCRYPTED_RESPONSE")
        response_path = run / ("response_" + header["run_id"] + ".guardian")
        response = wire.write_bundle(
            response_path, "response", header["run_id"],
            {"result.a": encrypted_result["a"], "result.b": encrypted_result["b"]},
            request_sha256=digest)
        report["response"] = {"path": str(response_path), "bytes": response["bytes"],
                              "sha256": response["sha256"]}
        report["result"] = PASS_RESULT
        stage("ENCRYPTED_RESPONSE_WRITTEN")
        code = 0
    except Exception as error:
        report["error"] = {"type": type(error).__name__, "message": str(error)[:2000]}
        print("WORKER_FAILURE_STAGE=" + report["stage"], flush=True)
    finally:
        report["total_seconds"] = round(time.monotonic() - started, 6)
        write_json(run / "worker_result.json", report)
    return code


def stop_owned_child(child):
    """Stop only the subprocess created for this invocation; no process search."""
    if child.poll() is not None:
        return True
    try:
        child.terminate()
        child.wait(timeout=10)
    except (OSError, subprocess.TimeoutExpired):
        if child.poll() is None:
            try:
                child.kill()
                child.wait(timeout=10)
            except (OSError, subprocess.TimeoutExpired):
                return child.poll() is not None
    return child.poll() is not None


def monitor_child(child, stdout_path, *, time_limit=TIME_LIMIT_SECONDS):
    started = time.monotonic()
    heartbeat = started + HEARTBEAT_SECONDS
    offset, pending, stage, stopped = 0, "", "STARTING", None

    def drain():
        nonlocal offset, pending, stage
        with Path(stdout_path).open("rb") as handle:
            handle.seek(offset)
            chunk = handle.read(65536)
        offset += len(chunk)
        pending += chunk.decode("utf-8", errors="replace")
        lines = pending.split("\n")
        pending = lines.pop()[-8192:]
        for line in lines:
            line = line.rstrip("\r")[:8192]
            print(line, flush=True)
            if line.startswith("HANDOFF_STAGE="):
                stage = line.partition("=")[2][:120]

    try:
        while child.poll() is None:
            drain()
            now = time.monotonic()
            if now - started >= time_limit:
                stopped = "TIME_LIMIT_REACHED"
                stop_owned_child(child)
                break
            if now >= heartbeat:
                print("WORKER_RUNNING_STAGE=" + stage + " ELAPSED_SECONDS=" + str(round(now - started)),
                      flush=True)
                heartbeat = now + HEARTBEAT_SECONDS
            time.sleep(0.25)
    except KeyboardInterrupt:
        stopped = "USER_INTERRUPTED"
        stop_owned_child(child)
    finally:
        if child.poll() is None:
            stop_owned_child(child)
        drain()
    return stopped, stage


def accept_child_response(report, run, request_sha256, child_exit, stopped):
    require(stopped is None and child_exit == 0 and report.get("result") == PASS_RESULT
            and report.get("stage") == "ENCRYPTED_RESPONSE_WRITTEN"
            and report.get("encrypted_component_evaluated") is True,
            "CHILD_EXIT_OR_RESULT_GATE_FAILED")
    require(report.get("request_sha256") == request_sha256
            and report.get("secret_key_argument_or_file_accepted") is False
            and report.get("key_generation_called") is False
            and report.get("decryption_called") is False,
            "CHILD_SCOPE_OR_REQUEST_GATE_FAILED")
    response = report.get("response") or {}
    run_id = report.get("run_id")
    require(type(run_id) is str and re.fullmatch(r"[0-9a-f-]{36}", run_id) is not None,
            "CHILD_RUN_ID_INVALID")
    expected_path = Path(run) / ("response_" + run_id + ".guardian")
    require(response.get("path") == str(expected_path), "CHILD_RESPONSE_PATH_MISMATCH")
    wire = load_wire()
    _, _, observed = wire.read_bundle(
        expected_path, "response", expected_sha256=response.get("sha256"),
        expected_run_id=run_id, expected_request_sha256=request_sha256)
    require(observed == response.get("sha256") and expected_path.stat().st_size == response.get("bytes"),
            "CHILD_RESPONSE_RECHECK_FAILED")


def concise_report(report, receipt, disposition, child_exit):
    response = report.get("response") or {}
    public = report.get("worker_evaluation") or {}
    return {
        "WORKER_RESULT": report.get("result"), "STAGE": report.get("stage"),
        "RUN_ID": report.get("run_id"), "GPU_NAME": (report.get("selected_device") or {}).get("name"),
        "REQUEST_SHA256": report.get("request_sha256"),
        "RESPONSE_FILE": response.get("path"), "RESPONSE_BYTES": response.get("bytes"),
        "RESPONSE_SHA256": response.get("sha256"),
        "ENCRYPTED_COMPONENT_EVALUATED": report.get("encrypted_component_evaluated", False),
        "SECRET_KEY_ARGUMENT_OR_FILE_ACCEPTED": False,
        "SECRET_KEY_PRESENCE_ON_HOST_ATTESTED": False,
        "KEY_GENERATION_CALLED": False, "DECRYPTION_CALLED": False,
        "RESULT_CORRECTNESS_VERIFIED": False, "CONFIDENTIALITY_ESTABLISHED": False,
        "GPU_EXECUTION_ATTESTED": False, "FULL_MODEL_INFERENCE_TESTED": False,
        "CIRCUIT_SECONDS_WITH_FIRST_COMPILATION": public.get("circuit_seconds_including_first_use_compilation"),
        "TOTAL_SECONDS": report.get("total_seconds"), "CHILD_EXIT": child_exit,
        "PROCESS_DISPOSITION": disposition, "ERROR": report.get("error"),
        "RESULT_JSON": str(receipt), "PRODUCTION_KEY_RELEASE": "DENIED",
    }


def run_parent(request, request_sha256, output_parent):
    require_runtime()
    request = Path(request).absolute()
    parent = Path(output_parent).expanduser().absolute()
    parent.mkdir(parents=True, exist_ok=True)
    require(not parent.is_symlink() and parent.is_dir(), "INVALID_OUTPUT_PARENT")
    run = Path(tempfile.mkdtemp(prefix="windows_handoff_", dir=str(parent)))
    print("RUN_DIR=" + str(run), flush=True)
    print("TEST_SCOPE=WINDOWS_GPU_CIPHERTEXT_EVALUATION_ONLY", flush=True)
    print("TIME_LIMIT_SECONDS=" + str(TIME_LIMIT_SECONDS), flush=True)
    environment = {key: value for key, value in os.environ.items()
                   if not key.upper().startswith(("PYTHON", "PIP_", "VIRTUAL_ENV"))}
    environment["PYTHONDONTWRITEBYTECODE"] = "1"
    command = [sys.executable, "-B", "-I", str(Path(__file__).resolve()),
               "--request", str(request), "--request-sha256", request_sha256,
               "--child-run", str(run)]
    stdout_path, stderr_path = run / "worker_stdout.txt", run / "worker_stderr.txt"
    child, stopped, stage = None, None, "CHILD_START"
    started = time.monotonic()
    report = {}
    try:
        with stdout_path.open("xb") as output, stderr_path.open("xb") as errors:
            child = subprocess.Popen(command, cwd=run, env=environment, stdout=output, stderr=errors)
            stopped, stage = monitor_child(child, stdout_path)
        report = read_json(run / "worker_result.json")
        accept_child_response(report, run, request_sha256, child.returncode, stopped)
        passed = True
    except Exception as error:
        passed = False
        report.update(result="FAILED_OR_UNAVAILABLE", stage=report.get("stage", stage),
                      request_sha256=request_sha256,
                      error=report.get("error") or {"type": type(error).__name__, "message": str(error)[:2000]})
    finally:
        if child is not None and child.poll() is None:
            stop_owned_child(child)
    exited = child is not None and child.poll() is not None
    disposition = "EXITED" if exited else ("NOT_STARTED" if child is None else "EXIT_UNCONFIRMED")
    if not exited:
        passed = False
        report["result"] = "FAILED_OR_UNAVAILABLE"
    report["parent_wall_seconds"] = round(time.monotonic() - started, 6)
    receipt = run / "run_receipt.json"
    child_exit = child.returncode if child is not None else None
    summary = concise_report(report, receipt, disposition, child_exit)
    write_json(receipt, {"schema": "swarm.guardian.windows-handoff-run.v1", "result": summary,
                         "child_report": report, "stopped_reason": stopped,
                         "stdout_log": str(stdout_path), "stderr_log": str(stderr_path),
                         "time_limit_seconds": TIME_LIMIT_SECONDS, "packages_installed": False})
    print(json.dumps(summary, indent=2, sort_keys=True), flush=True)
    return 0 if passed else 2


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--request", type=Path, required=True)
    parser.add_argument("--request-sha256", type=digest_argument, required=True)
    parser.add_argument("--output-parent", type=Path, default=Path.home() / "swarm-guardian-research")
    parser.add_argument("--child-run", type=Path, help=argparse.SUPPRESS)
    args = parser.parse_args(argv)
    try:
        if args.child_run is not None:
            return run_child(args.request, args.request_sha256, args.child_run)
        return run_parent(args.request, args.request_sha256, args.output_parent)
    except Exception as error:
        print("WORKER_RESULT=FAILED_OR_UNAVAILABLE", flush=True)
        print("ERROR=" + type(error).__name__ + ": " + str(error)[:2000], flush=True)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
