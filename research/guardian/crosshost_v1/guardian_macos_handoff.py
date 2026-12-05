#!/usr/bin/env python3
"""One disposable Mac-owner session for the fixed encrypted-weight experiment.

Only the request/response bundles move between computers. The synthetic fixture
and fresh secret key stay in this process's memory. A human confirms completed
response transfer before one decryption attempt. No network service, automatic
feedback to a worker, package installation, or secret-key file is provided.
"""
from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import platform
import secrets
import select
import subprocess
import sys
import tempfile
import time
import uuid

# The downloaded code directory is explicit even under Python isolated mode.
sys.path.insert(0, str(Path(__file__).resolve().parent))

WAIT_SECONDS = 7200
TOTAL_LIMIT_SECONDS = WAIT_SECONDS + 1800
PASS_RESULT = "PASS_OWNER_VERIFIED_EXTERNAL_ENCRYPTED_COMPONENT"


def require(ok, message):
    if not ok:
        raise RuntimeError(message)


def write_json(path, value):
    with Path(path).open("x", encoding="utf-8", newline="\n") as handle:
        json.dump(value, handle, sort_keys=True, indent=2, allow_nan=False)
        handle.write("\n")


def read_public_json(path, maximum=131072):
    require(not path.is_symlink() and path.is_file(), "PUBLIC_RECEIPT_MISSING")
    with path.open("rb") as handle:
        data = handle.read(maximum + 1)
    require(len(data) <= maximum, "PUBLIC_RECEIPT_TOO_LARGE")
    value = json.loads(data)
    require(type(value) is dict, "PUBLIC_RECEIPT_NOT_OBJECT")
    return value


def check_host():
    require(sys.platform == "darwin" and platform.machine() == "arm64"
            and sys.version_info[:2] == (3, 9) and sys.maxsize > 2**32,
            "EXISTING_MAC_ARM64_PYTHON39_REQUIRED")
    require(sys.prefix != sys.base_prefix, "EXISTING_RESEARCH_VENV_REQUIRED")
    require(sys.flags.isolated and sys.flags.dont_write_bytecode,
            "RUN_WITH_PYTHON_MINUS_B_MINUS_I")


def exact_owner_selector(backend):
    found = [record for record in backend.inspect_devices()
             if record["name"] == "Apple M4" and record["vendor_id"] == 16940800
             and record["is_gpu"] and not record["is_cpu"]
             and record["available"] and record["compiler_available"]]
    require(len(found) == 1, "EXPECTED_EXACTLY_ONE_AVAILABLE_APPLE_M4")
    record = found[0]
    return {"platform_index": record["platform_index"],
            "device_index": record["device_index"],
            "expected_name": record["name"],
            "expected_vendor_id": record["vendor_id"]}


def compare_private_result(np, fixture, bits):
    require(type(fixture) is np.ndarray and fixture.dtype == np.dtype("uint8")
            and fixture.shape == (2, 2) and (fixture <= 15).all(),
            "PRIVATE_FIXTURE_SCHEMA_MISMATCH")
    require(type(bits) is np.ndarray and bits.dtype == np.dtype("bool")
            and bits.shape == (2, 7), "DECRYPTED_RESULT_SCHEMA_MISMATCH")
    # This tiny owner-side reference checks correctness; it is not worker inference.
    expected = 3 * fixture[:, 0].astype(np.uint16) + 5 * fixture[:, 1].astype(np.uint16)
    expected_bits = ((expected[:, None] >> np.arange(7, dtype=np.uint16)) & 1).astype(bool)
    try:
        mismatch_bits = int(np.count_nonzero(bits != expected_bits))
        mismatch_outputs = int(np.count_nonzero(np.any(bits != expected_bits, axis=1)))
        return {"COMPARED_BITS": 14, "COMPARED_OUTPUTS": 2,
                "MISMATCH_COUNT": mismatch_bits,
                "OUTPUT_MISMATCH_COUNT": mismatch_outputs,
                "EXACT_MATCH": mismatch_bits == 0 and mismatch_outputs == 0}
    finally:
        expected.fill(0)
        expected_bits.fill(False)


def wait_for_transfer_confirmation(seconds=WAIT_SECONDS):
    require(sys.stdin.isatty(), "INTERACTIVE_MAC_TERMINAL_REQUIRED")
    print("\nKeep this Mac terminal open. Transfer the request to Windows, run the", flush=True)
    print("worker, and copy its response to RESPONSE_DESTINATION above.", flush=True)
    print("After that copy has finished, return here and press Enter ONCE.", flush=True)
    print("To cancel this disposable session, type cancel and press Enter.", flush=True)
    deadline = time.monotonic() + seconds
    while True:
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise TimeoutError("OWNER_RESPONSE_WAIT_EXPIRED")
        readable, _, _ = select.select([sys.stdin], [], [], min(remaining, 30))
        if readable:
            line = sys.stdin.readline()
            require(line != "", "OWNER_TERMINAL_INPUT_CLOSED")
            require(not line.strip(), "OWNER_SESSION_CANCELLED")
            return


def run_owner_child(run):
    import guardian_handoff_wire as wire
    import guardian_nufhe_backend as backend
    from guardian_fhe_circuit import build_circuit

    report = {
        "SCHEMA": "swarm.guardian.mac-owner-handoff.v1",
        "RESULT": "FAILED_OR_UNAVAILABLE", "ERROR": None,
        "KEY_CREATION_ATTEMPTED": False, "FHE_MATERIAL_RETURNED": False,
        "REQUEST_PREPARED": False, "DECRYPTION_ATTEMPTS": 0,
        "DECRYPTION_RETURNED": False, "EXACT_MATCH": None,
        "COMPARED_BITS": 0, "COMPARED_OUTPUTS": 0, "MISMATCH_COUNT": None,
        "SECRET_KEY_INCLUDED_IN_REQUEST": False,
        "APPLICATION_SECRET_KEY_FILE_WRITTEN": False,
        "SECRET_KEY_DOWNLOAD_SCOPE": "OWNER_LOCAL_RAM_ONLY",
        "HOST_SECRET_ARRAY_LOGICALLY_CLEARED": False,
        "TRANSFER_MODE": "MANUAL_FILES_WITH_EXPLICIT_OWNER_CONFIRMATION",
        "HOST_SEPARATION_SCOPE": "PROCEDURAL_TWO_COMPUTER_WORKFLOW_NOT_ATTESTED",
        "REMOTE_WORKER_IDENTITY_ATTESTED": False,
        "REMOTE_GPU_EXECUTION_ATTESTED": False,
        "CONFIDENTIALITY_ESTABLISHED": False, "FULL_MODEL_INFERENCE_TESTED": False,
        "PHYSICAL_ZEROIZATION_VERIFIED": False, "PRODUCTION_KEY_RELEASE": "DENIED",
    }
    fixture = secret = decoded = None
    phase = "DEPENDENCY_AND_DEVICE_CHECK"
    start = time.monotonic()
    try:
        check_host()
        require(build_circuit().manifest()["circuit_sha256"] == wire.CIRCUIT_SHA256,
                "FIXED_CIRCUIT_MISMATCH")
        print("OWNER_STAGE=" + phase, flush=True)
        selector = exact_owner_selector(backend)
        # Source and dependency checks execute before cryptographic imports.
        deps = backend._load_backend()
        np = deps["np"]
        run_id = str(uuid.uuid4())
        report["RUN_ID"] = run_id
        fixture = np.array([secrets.randbelow(16) for _ in range(4)], dtype=np.uint8).reshape(2, 2)
        phase = "FRESH_MAC_KEY_GENERATION_AND_ENCRYPTION"
        print("OWNER_STAGE=" + phase, flush=True)
        report["KEY_CREATION_ATTEMPTED"] = True
        secret, cloud, weights, owner_metadata = backend.create_owner_material(
            fixture, selector, with_metadata=True)
        report["FHE_MATERIAL_RETURNED"] = True
        report["OWNER_DEVICE"] = owner_metadata["device"]
        report["OWNER_KEY_GENERATION_SECONDS"] = owner_metadata["key_generation_seconds"]
        report["OWNER_ENCRYPTION_SECONDS"] = owner_metadata["encryption_seconds"]
        request = run / ("request_" + run_id + ".guardian")
        response = run / ("response_" + run_id + ".guardian")
        outgoing = {"cloud." + name: array for name, array in cloud.items()}
        outgoing.update({"weights." + name: array for name, array in weights.items()})
        request_info = wire.write_bundle(request, "request", run_id, outgoing)
        request_sha = request_info["sha256"]
        report["REQUEST_PREPARED"] = True
        report["REQUEST_SHA256"] = request_sha
        report["REQUEST_BYTES"] = request_info["bytes"]
        report["REQUEST_FILE"] = str(request)
        report["RESPONSE_DESTINATION"] = str(response)
        # These arrays are evaluation material/ciphertext, never the owner's secret.
        del outgoing, cloud, weights
        phase = "WAITING_FOR_MANUAL_FILE_TRANSFER"
        write_json(run / "request_ready.json", {
            "RUN_ID": run_id, "REQUEST_FILE": str(request),
            "REQUEST_SHA256": request_sha, "REQUEST_BYTES": request_info["bytes"],
            "RESPONSE_DESTINATION": str(response),
            "SECRET_KEY_INCLUDED_IN_REQUEST": False,
            "SECRET_KEY_RETAINED_ONLY_IN_OWNER_PROCESS_MEMORY": True,
            "OWNER_WAIT_SECONDS": WAIT_SECONDS,
        })
        print("OWNER_STAGE=" + phase, flush=True)
        for key in ("RUN_ID", "REQUEST_FILE", "REQUEST_SHA256", "REQUEST_BYTES", "RESPONSE_DESTINATION"):
            print(key + "=" + str(report[key]), flush=True)
        print("OWNER_READY_FOR_TRANSFER=true", flush=True)
        print("SECRET_KEY_INCLUDED_IN_REQUEST=false", flush=True)
        print("OWNER_WAIT_SECONDS=" + str(WAIT_SECONDS), flush=True)
        wait_for_transfer_confirmation()
        phase = "VALIDATING_SINGLE_RESPONSE"
        print("OWNER_STAGE=" + phase, flush=True)
        _, returned, response_sha = wire.read_bundle(
            response, "response", expected_run_id=run_id,
            expected_request_sha256=request_sha)
        report["RESPONSE_SHA256"] = response_sha
        result = {name: returned["result." + name] for name in ("a", "b")}
        phase = "ONE_OWNER_DECRYPTION_AND_COMPARISON"
        print("OWNER_STAGE=" + phase, flush=True)
        report["DECRYPTION_ATTEMPTS"] = 1
        decoded, decryption_metadata = backend.decrypt_at_owner(
            secret, result, selector, with_metadata=True)
        report["DECRYPTION_RETURNED"] = True
        report["OWNER_DECRYPTION_SECONDS"] = decryption_metadata["decryption_seconds"]
        report.update(compare_private_result(np, fixture, decoded))
        require(report["EXACT_MATCH"] is True, "RETURNED_ENCRYPTED_RESULT_DID_NOT_MATCH")
        report["RESULT"] = PASS_RESULT
        phase = "OWNER_VERIFIED_EXTERNAL_RESULT"
    except (Exception, KeyboardInterrupt) as error:
        report["ERROR"] = {"type": type(error).__name__, "message": str(error)[:2000]}
    finally:
        if secret is not None:
            secret.fill(0)
            report["HOST_SECRET_ARRAY_LOGICALLY_CLEARED"] = bool((secret == 0).all())
        if fixture is not None:
            fixture.fill(0)
        if decoded is not None:
            decoded.fill(False)
        report["STAGE"] = phase
        report["TOTAL_SECONDS_INCLUDING_MANUAL_TRANSFER"] = round(time.monotonic() - start, 3)
        write_json(run / "owner_child_result.json", report)
    return 0 if report["RESULT"] == PASS_RESULT else 2


def stop_owned_child(child):
    # A terminal Ctrl-C also reaches the child. Give its finally block a short
    # opportunity to clear the retained host array and save its public receipt.
    if child.poll() is None:
        try:
            child.wait(timeout=2)
            return
        except subprocess.TimeoutExpired:
            pass
        child.terminate()
    try:
        child.wait(timeout=10)
    except subprocess.TimeoutExpired:
        child.kill()
        child.wait(timeout=10)


def accept_owner_report(report, child_exit, stop_reason):
    counts = {"COMPARED_BITS": 14, "COMPARED_OUTPUTS": 2,
              "MISMATCH_COUNT": 0, "OUTPUT_MISMATCH_COUNT": 0,
              "DECRYPTION_ATTEMPTS": 1}
    flags = ("EXACT_MATCH", "DECRYPTION_RETURNED", "REQUEST_PREPARED",
             "FHE_MATERIAL_RETURNED", "KEY_CREATION_ATTEMPTED",
             "HOST_SECRET_ARRAY_LOGICALLY_CLEARED")
    return (stop_reason is None and type(child_exit) is int and child_exit == 0
            and report.get("RESULT") == PASS_RESULT and report.get("ERROR") is None
            and all(type(report.get(key)) is int and report[key] == expected
                    for key, expected in counts.items())
            and all(report.get(key) is True for key in flags)
            and report.get("SECRET_KEY_INCLUDED_IN_REQUEST") is False
            and report.get("APPLICATION_SECRET_KEY_FILE_WRITTEN") is False)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--owner-child", type=Path, help=argparse.SUPPRESS)
    args = parser.parse_args()
    if args.owner_child is not None:
        return run_owner_child(args.owner_child.resolve())
    check_host()
    require(sys.stdin.isatty(), "INTERACTIVE_MAC_TERMINAL_REQUIRED")
    os.umask(0o077)
    base = Path.home() / "swarm-guardian-research"
    base.mkdir(exist_ok=True)
    run = Path(tempfile.mkdtemp(prefix="mac_owner_handoff_", dir=str(base)))
    print("RUN_DIR=" + str(run), flush=True)
    print("OWNER_TOTAL_TIME_LIMIT_SECONDS=" + str(TOTAL_LIMIT_SECONDS), flush=True)
    env = {key: value for key, value in os.environ.items()
           if not key.upper().startswith(("PYTHON", "PIP_", "VIRTUAL_ENV"))}
    child = None
    reason = None
    report = {}
    try:
        child = subprocess.Popen([sys.executable, "-B", "-I", str(Path(__file__).resolve()),
                                  "--owner-child", str(run)], cwd=run, env=env)
        deadline = time.monotonic() + TOTAL_LIMIT_SECONDS
        while child.poll() is None:
            if time.monotonic() >= deadline:
                reason = "OWNER_TOTAL_TIME_LIMIT_REACHED"
                break
            time.sleep(0.5)
    except KeyboardInterrupt:
        reason = "OWNER_CANCELLED"
    except Exception as error:
        reason = type(error).__name__ + ": " + str(error)
    finally:
        if child is not None:
            stop_owned_child(child)
    try:
        report = read_public_json(run / "owner_child_result.json")
    except Exception:
        report = {"RESULT": "FAILED_OR_UNAVAILABLE", "CHILD_RESULT_AVAILABLE": False,
                  "PHYSICAL_ZEROIZATION_VERIFIED": False, "PRODUCTION_KEY_RELEASE": "DENIED"}
    report["CHILD_EXIT"] = None if child is None else child.returncode
    report["PROCESS_DISPOSITION"] = "NOT_STARTED" if child is None else "EXITED"
    report["PARENT_STOP_REASON"] = reason
    accepted = accept_owner_report(report, report["CHILD_EXIT"], reason)
    if not accepted:
        report["RESULT"] = "FAILED_OR_UNAVAILABLE"
    report["RESULT_JSON"] = str(run / "owner_receipt.json")
    write_json(run / "owner_receipt.json", report)
    print(json.dumps(report, sort_keys=True, indent=2, allow_nan=False), flush=True)
    return 0 if accepted else 2


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except Exception as error:
        print("OWNER_RESULT=FAILED_OR_UNAVAILABLE", flush=True)
        print("ERROR=" + type(error).__name__ + ": " + str(error), flush=True)
        raise SystemExit(2)
