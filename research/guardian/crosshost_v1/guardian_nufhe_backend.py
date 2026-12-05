#!/usr/bin/env python3
"""NuFHE adapter for a bounded, synthetic encrypted-weight component.

Status: SOURCE_REVIEWED_PORTABILITY_FORK_NOT_GPU_VALIDATED.

This module uses constructors reviewed at NuFHE commit
638e12e931fe39c0a5cd5ee5d271d40084e29b31 plus the disclosed Swarm1 signed
torus-conversion patch. It does not certify the parameters,
dependencies, GPU driver, worker, or cryptographic implementation. It reads a
bounded set of installed source files before cryptographic imports, and performs
no file writes, network I/O, installation, or object serialization. Installed
backend libraries may cache compiled kernels. This adapter never calls NuFHE's
pickle-based load/dump methods.

The caller supplies fixed-shape numeric arrays and is responsible for a bounded
wire format, host separation, private owner storage, and a one-shot workflow
without an observable decryption/acceptance oracle. Only synthetic fixtures
belong here. Never place the owner secret key on the worker host.

Worker inference requires an explicitly selected OpenCL GPU. Owner key creation,
encryption and decryption may use an explicitly selected OpenCL GPU or CPU; that
is owner cryptographic work, not a CPU fallback for worker inference. Both roles
require a compatible OpenCL runtime. There is no automatic backend selection.
"""

from __future__ import annotations

from contextlib import contextmanager
from importlib import import_module, metadata, util
import hashlib
from pathlib import Path
import re
import time
from typing import Any, Mapping

from guardian_fhe_circuit import build_circuit, evaluate


SOURCE_REFERENCE_COMMIT = "638e12e931fe39c0a5cd5ee5d271d40084e29b31"
REVIEW_STATUS = "SOURCE_REVIEWED_PORTABILITY_FORK_NOT_GPU_VALIDATED"
SOURCE_IDENTITY_PROFILE = "UPSTREAM_COMMIT_PLUS_SWARM1_PHASE_TO_T32_PATCH"
PARAMETER_PROFILE = "nufhe-0.0.3-default-ntt-research"
CANDIDATE_VERSIONS = {"numpy": "1.26.4", "reikna": "0.8.0", "nufhe": "0.0.3+swarm1",
                      "pyopencl": "2023.1.4", "pytools": "2023.1.1", "mako": "1.3.10",
                      "markupsafe": "3.0.3", "platformdirs": "3.11.0", "funcsigs": "1.0.2"}

# Git blob identities retrieved from the full, non-truncated tree at the source
# reference above. Exact bytes (including line endings) are required; no .git
# directory is needed. numeric_functions.py is the one disclosed runtime-source
# exception, pinned to its patched bytes below. This is a bounded static-file
# check, not runtime attestation. The original source and full diff accompany it.
NUFHE_REFERENCE_FILES = {
    "__init__.py": (1391, "831537de89ad493e0084b0b232fe8bc745dad7ea"),
    "api_high_level.py": (13958, "b7b07eb8bcc82abf64be150b0810ffd3e5c160bc"),
    "api_low_level.py": (9929, "b18f8a8490e22203b22b39a7b125563923ce53da"),
    "blind_rotate.mako": (8562, "44f582c3425e4f31ce5037fc42b162df2f53d6e1"),
    "blind_rotate.py": (11752, "c99f688e1ea0794e315ee1f380fcb6062407b803"),
    "bootstrap.py": (7760, "0d5326c2da23750d6835541bc956dd966f2519af"),
    "computation_cache.py": (1922, "8d3ad76f845d49e7eea42498e6c804cde3473b9a"),
    "gates.py": (25023, "17306a2c0b71eef7a9b48c4915107a8d2d3c86e6"),
    "lwe.py": (14817, "3f05ef3fa68eaf6adac92ee76a1d1d5532da62ab"),
    "lwe_cpu.py": (4440, "0128a7bea6a58a3856a817e9eec5346242d0bd9e"),
    "lwe_gpu.mako": (6079, "eacc62d1a5542136de108b5f4112dc3010c606c7"),
    "lwe_gpu.py": (12777, "6ae41c2f65b6282de5a0a96aaa18cd2c8dd690f1"),
    "numeric_functions.py": (1989, "8708f614886a5591546db3662fe18118c7178091"),
    "numeric_functions_cpu.py": (1167, "1326f8bbe37fb0d9126e4df2ea489745cf6ff4e1"),
    "numeric_functions_gpu.py": (2454, "e7319b48dd4c5deb36aa3cc076673ef8c02b22c2"),
    "operators_integer.py": (3340, "1bddbe1c5625669d6d8550686b51a7addde8b441"),
    "performance.py": (10174, "eedf1f36a289ea93a6c9f104f015540d213c38f0"),
    "polynomial_transform.py": (1535, "1f5ebe43c80ebf0f491fbfc023ba5d8a7a1c3c38"),
    "polynomial_transform_fft.py": (3501, "e008112e688791b3f4d3012cf7720aa9dd75649e"),
    "polynomial_transform_ntt.py": (4262, "18489842d3cef6b4fc881c7c5f947fe8e907790d"),
    "polynomials.py": (3648, "19f09b74d3354fb5fc8ad0a519d48d772fdfa1e1"),
    "polynomials_cpu.py": (2295, "2506da6c939770d0ad66e18533a6fceb1553b8b4"),
    "polynomials_gpu.mako": (2448, "6819e41420736f35b128fe0338b5e956dc44dba3"),
    "polynomials_gpu.py": (3093, "1e6ab51094fd78f47319ff31fa1c95eb36443b44"),
    "random_numbers.py": (5258, "ad7f656b3b21913f76dcdcf6ffcc2598d0083e8b"),
    "tgsw.py": (5931, "0424ed461eccc426d8cc45528491debb32107e8d"),
    "tgsw_cpu.py": (4618, "bfdb5082dbe74efd09557de89913cd5a521f3d25"),
    "tgsw_gpu.mako": (1406, "8ae832475db699ce6c5332ebb306c396145e2a96"),
    "tgsw_gpu.py": (7841, "1eef646724f47ab84ba742d3f4a719dcea63eef5"),
    "tlwe.py": (7358, "e18b201dc0df955ac545c2b9daa1c577ab7358c1"),
    "tlwe_cpu.py": (3082, "1436486030be6359720a3c20a152b9d42ff71494"),
    "tlwe_gpu.mako": (2553, "1f8985a2d8babef912b77f8fadd89bc287241ec9"),
    "tlwe_gpu.py": (8871, "34c0c80f34fe27eeac589bf6cfea468631ea1cf3"),
    "transform/__init__.py": (949, "5b671be68b0e9a3e7d1fa43b2952f4df75ca4176"),
    "transform/arithmetic.mako": (32045, "71cb94e82969025fccd2b81a2a5598e603b40063"),
    "transform/arithmetic.py": (8472, "f53ad5e5843e1f5471bcf5965a37356158921ec0"),
    "transform/computation.mako": (4216, "0f6379e7dca388549a7edb8ec35ecd45a5e8f278"),
    "transform/computation.py": (3712, "6ae800f3cbc95c558ff6122f0c7bb1fabe9e4a54"),
    "transform/fft.mako": (9434, "986f4930126f0e76b14b3f1ffcb03be0b8707349"),
    "transform/fft.py": (4335, "ed6a0c195dcb25267805be36787b1e429647dc56"),
    "transform/ntt.mako": (13350, "8f430532525d66e64e07b961e7f4c5ce8469e091"),
    "transform/ntt.py": (5549, "b11a3ef6e392daa7e377e83aaf09dd63e26e7d6d"),
    "transform/ntt_cpu.py": (5006, "d872216c2b0b34fea719d3976e4fc5fc0b716a2b"),
    "utils.py": (549, "f9b7cd21fc7176ff8144f18d0ccedfc98444d5dd"),
}

# PyOpenCL is deliberately not called compatible solely because it is installed.
# Its observed version is recorded; actual device execution remains a prerequisite.
PACKAGE_NAMES = tuple(CANDIDATE_VERSIONS)
CLOUD_SCHEMA = {
    "bk_coeff": ("uint64", (500, 2, 2, 2, 1024)),
    "bk_variances": ("float32", (500, 2, 2)),
    "ks_a": ("int32", (1024, 8, 4, 500)),
    "ks_b": ("int32", (1024, 8, 4)),
    "ks_variances": ("float32", (1024, 8, 4)),
}
WEIGHT_SCHEMA = {"a": ("int32", (2, 2, 4, 500)), "b": ("int32", (2, 2, 4))}
RESULT_SCHEMA = {"a": ("int32", (2, 7, 500)), "b": ("int32", (2, 7))}


class BackendUnavailable(RuntimeError):
    """The selected candidate backend or device cannot be used as requested."""


def _verify_reference_root(package_root: Path) -> dict[str, Any]:
    checked = 0
    issues = []
    for relative, (expected_size, expected_blob) in NUFHE_REFERENCE_FILES.items():
        try:
            with (package_root / relative).open("rb") as source:
                # Reading one extra byte detects growth without trusting stat size.
                contents = source.read(expected_size + 1)
            if len(contents) != expected_size:
                issues.append({"file": relative, "status": "SIZE_MISMATCH"})
                continue
            header = b"blob " + str(expected_size).encode("ascii") + b"\x00"
            observed = hashlib.sha1(header + contents).hexdigest()
            if observed != expected_blob:
                issues.append({"file": relative, "status": "BLOB_MISMATCH"})
                continue
            checked += 1
        except OSError:
            issues.append({"file": relative, "status": "SOURCE_UNREADABLE_OR_ABSENT"})
    return {
        "verified": checked == len(NUFHE_REFERENCE_FILES) and not issues,
        "expected_files": len(NUFHE_REFERENCE_FILES),
        "matching_files": checked,
        "issues": issues,
        "scope": "44_KNOWN_PY_AND_MAKO_FILES_ONLY_NOT_RUNTIME_ATTESTATION",
        "dependency_code_or_import_hooks_verified": False,
        "compiled_bytecode_or_driver_verified": False,
    }


def verify_installed_source_reference() -> dict[str, Any]:
    """Read bounded installed NuFHE sources; never import the cryptographic package."""
    try:
        distribution = metadata.distribution("nufhe")
        package_root = Path(distribution.locate_file("nufhe"))
    except (metadata.PackageNotFoundError, TypeError, OSError):
        return {"verified": False, "expected_files": len(NUFHE_REFERENCE_FILES),
                "matching_files": 0, "issues": [{"status": "NUFHE_DISTRIBUTION_NOT_LOCATED"}],
                "scope": "44_KNOWN_PY_AND_MAKO_FILES_ONLY_NOT_RUNTIME_ATTESTATION"}
    result = _verify_reference_root(package_root)
    try:
        spec = util.find_spec("nufhe")
        origin_matches = (spec is not None and spec.origin is not None
                          and Path(spec.origin).resolve() == (package_root / "__init__.py").resolve())
    except (ImportError, ValueError, OSError):
        origin_matches = False
    result["import_origin_matches_distribution"] = origin_matches
    if not origin_matches:
        result["verified"] = False
        result["issues"].append({"status": "IMPORT_ORIGIN_MISMATCH"})
    return result


def backend_status() -> dict[str, Any]:
    """Inspect installed package metadata; do not create an OpenCL context."""
    versions: dict[str, str | None] = {}
    for package in PACKAGE_NAMES:
        try:
            versions[package] = metadata.version(package)
        except metadata.PackageNotFoundError:
            versions[package] = None
    mismatches = {
        name: {"expected": version, "observed": versions[name]}
        for name, version in CANDIDATE_VERSIONS.items()
        if versions[name] != version
    }
    if versions["pyopencl"] is None:
        mismatches["pyopencl"] = {"expected": "installed and separately tested", "observed": None}
    source_check = verify_installed_source_reference()
    return {
        "review_status": REVIEW_STATUS,
        "source_reference_commit": SOURCE_REFERENCE_COMMIT,
        "source_identity_profile": SOURCE_IDENTITY_PROFILE,
        "unmodified_upstream_source": False,
        "runtime_source_patch": {"id": "SWARM1_PHASE_TO_T32_SIGNED_NORMALIZATION",
                                 "file": "numeric_functions.py",
                                 "original_git_blob_sha1": "6fc2ca4f5016c9eac99a780c240b29597907e61b",
                                 "patched_bytes": NUFHE_REFERENCE_FILES["numeric_functions.py"][0],
                                 "patched_git_blob_sha1": NUFHE_REFERENCE_FILES["numeric_functions.py"][1],
                                 "gpu_kernels_changed": False},
        "installed_source_matches_reference_verified": source_check["verified"],
        "installed_source_check": source_check,
        "parameter_profile": PARAMETER_PROFILE,
        "observed_versions": versions,
        "candidate_version_mismatches": mismatches,
        "candidate_version_requirements_met": not mismatches,
        "runtime_compatibility_verified": False,
        "cryptographic_security_verified": False,
        "gpu_execution_attested": False,
        "production_model_key_release": "DENIED",
    }


def _device_metadata(cl: Any, platform: Any, device: Any, pi: int, di: int) -> dict[str, Any]:
    device_type = int(device.type)
    return {
        "platform_index": pi,
        "device_index": di,
        "selector": f"{pi}:{di}",
        "platform_name": str(platform.name).strip(),
        "platform_vendor": str(platform.vendor).strip(),
        "platform_version": str(platform.version).strip(),
        "name": str(device.name).strip(),
        "vendor": str(device.vendor).strip(),
        "vendor_id": int(device.vendor_id),
        "device_type_bits": device_type,
        "is_gpu": bool(device_type & int(cl.device_type.GPU)),
        "is_cpu": bool(device_type & int(cl.device_type.CPU)),
        "available": bool(device.available),
        "compiler_available": bool(device.compiler_available),
        "driver_version": str(device.driver_version).strip(),
        "device_version": str(device.version).strip(),
        "opencl_c_version": str(device.opencl_c_version).strip(),
        "global_memory_bytes": int(device.global_mem_size),
        "maximum_allocation_bytes": int(device.max_mem_alloc_size),
        "local_memory_bytes": int(device.local_mem_size),
        "maximum_workgroup_size": int(device.max_work_group_size),
        "compute_units": int(device.max_compute_units),
        "identity_scope": "PUBLIC_DRIVER_REPORTED_NOT_ATTESTED",
    }


def inspect_devices() -> list[dict[str, Any]]:
    """Enumerate public OpenCL properties without running kernels or selecting a device."""
    try:
        cl = import_module("pyopencl")
        records = []
        for pi, platform in enumerate(cl.get_platforms()):
            for di, device in enumerate(platform.get_devices()):
                records.append(_device_metadata(cl, platform, device, pi, di))
        return records
    except Exception as error:
        raise BackendUnavailable("OPENCL_DEVICE_ENUMERATION_FAILED: " + type(error).__name__) from error


def _selector_fields(selector: str | Mapping[str, Any]) -> tuple[int, int, str | None, int | None]:
    if isinstance(selector, str):
        match = re.fullmatch(r"(0|[1-9][0-9]{0,2}):(0|[1-9][0-9]{0,2})", selector)
        if match is None:
            raise ValueError("Device selector must be an explicit platform_index:device_index")
        return int(match.group(1)), int(match.group(2)), None, None
    if not isinstance(selector, Mapping):
        raise TypeError("Device selector must be a string or a mapping")
    allowed = {"platform_index", "device_index", "expected_name", "expected_vendor_id"}
    if not {"platform_index", "device_index"} <= set(selector) <= allowed:
        raise ValueError("Unexpected or missing device-selector fields")
    pi, di = selector["platform_index"], selector["device_index"]
    if type(pi) is not int or type(di) is not int or not (0 <= pi <= 999 and 0 <= di <= 999):
        raise ValueError("Device indices must be integers between zero and 999")
    name = selector.get("expected_name")
    vendor_id = selector.get("expected_vendor_id")
    if name is not None and (not isinstance(name, str) or not name.strip() or len(name) > 256):
        raise ValueError("Expected device name must be a short nonempty exact name")
    if vendor_id is not None and (type(vendor_id) is not int or not 0 <= vendor_id <= 0xFFFFFFFF):
        raise ValueError("Expected device vendor ID must be an unsigned integer")
    return pi, di, name, vendor_id


def _load_backend() -> dict[str, Any]:
    status = backend_status()
    if not status["candidate_version_requirements_met"]:
        names = ",".join(sorted(status["candidate_version_mismatches"]))
        raise BackendUnavailable("CANDIDATE_DEPENDENCY_PROFILE_NOT_MET: " + names)
    if not status["installed_source_matches_reference_verified"]:
        raise BackendUnavailable("INSTALLED_NUFHE_SOURCE_REFERENCE_MISMATCH")
    try:
        # This adapter supports OpenCL only. Configure its fixed-width device
        # spellings before NuFHE captures any module-global field templates.
        configure = import_module("guardian_opencl_codegen").configure_opencl_codegen
        codegen = configure()
        status["opencl_codegen"] = codegen
    except Exception as error:
        raise BackendUnavailable("OPENCL_CODEGEN_CONFIGURATION_FAILED: " + type(error).__name__) from error
    try:
        result = {
            "np": import_module("numpy"),
            "cl": import_module("pyopencl"),
            "nufhe": import_module("nufhe"),
            "cluda": import_module("reikna.cluda"),
            "lwe": import_module("nufhe.lwe"),
            "bootstrap": import_module("nufhe.bootstrap"),
            "tgsw": import_module("nufhe.tgsw"),
            "tlwe": import_module("nufhe.tlwe"),
            "polynomials": import_module("nufhe.polynomials"),
            "status": status,
        }
    except Exception as error:
        raise BackendUnavailable("CANDIDATE_BACKEND_IMPORT_FAILED: " + type(error).__name__) from error
    # Keep the actual FHE conversion gate. Swarm1 explicitly normalizes signed
    # words instead of relying on an out-of-range NumPy scalar constructor.
    try:
        numeric = import_module("nufhe.numeric_functions")
        for phase, space, expected in ((-1, 8, -536870912), (0, 8, 0),
                                       (1, 8, 536870912), (4, 8, -2147483648),
                                       (-1, 3, -1431655766)):
            value = numeric.phase_to_t32(phase, space)
            if not isinstance(value, result["np"].int32) or int(value) != expected:
                raise BackendUnavailable("TORUS_CONVERSION_SELF_CHECK_FAILED")
    except BackendUnavailable:
        raise
    except Exception as error:
        raise BackendUnavailable("TORUS_CONVERSION_SELF_CHECK_FAILED: " + type(error).__name__) from error
    return result


def _select_device(deps: Mapping[str, Any], selector: str | Mapping[str, Any], *, worker: bool):
    pi, di, expected_name, expected_vendor = _selector_fields(selector)
    cl = deps["cl"]
    try:
        platforms = cl.get_platforms()
        platform = platforms[pi]
        device = platform.get_devices()[di]
        record = _device_metadata(cl, platform, device, pi, di)
    except Exception as error:
        raise BackendUnavailable("EXPLICIT_OPENCL_DEVICE_UNAVAILABLE: " + type(error).__name__) from error
    if expected_name is not None and record["name"] != expected_name.strip():
        raise BackendUnavailable("EXPLICIT_DEVICE_NAME_MISMATCH")
    if expected_vendor is not None and record["vendor_id"] != expected_vendor:
        raise BackendUnavailable("EXPLICIT_DEVICE_VENDOR_MISMATCH")
    if worker and (not record["is_gpu"] or record["is_cpu"]):
        raise BackendUnavailable("WORKER_REQUIRES_GPU_NO_CPU_FALLBACK")
    if not record["available"] or not record["compiler_available"]:
        raise BackendUnavailable("SELECTED_DEVICE_OR_OPENCL_COMPILER_UNAVAILABLE")
    if worker and record["maximum_allocation_bytes"] < 65_536_000:
        raise BackendUnavailable("DEVICE_CANNOT_ALLOCATE_FIXED_KEYSWITCH_ARRAY")
    return device, record


@contextmanager
def _context(selector: str | Mapping[str, Any], *, worker: bool):
    started = time.perf_counter()
    deps = _load_backend()
    device, device_record = _select_device(deps, selector, worker=worker)
    thread = None
    try:
        thread = deps["cluda"].ocl_api().Thread(device)
        ctx = deps["nufhe"].Context(thread=thread, rng=deps["nufhe"].SecureRNG())
        params = deps["nufhe"].NuFHEParameters(transform_type="NTT", tlwe_mask_size=1)
        if (params.in_out_params.size != 500 or params.ks_decomp_length != 8
                or params.ks_log2_base != 2 or params.tgsw_params.decomp_length != 2
                or params.tgsw_params.bs_log2_base != 10
                or params.tgsw_params.tlwe_params.polynomial_degree != 1024
                or params.tgsw_params.tlwe_params.mask_size != 1
                or params.tgsw_params.tlwe_params.transform_type != "NTT"):
            raise BackendUnavailable("INSTALLED_NUFHE_PARAMETER_PROFILE_MISMATCH")
        public = {
            "backend": deps["status"],
            "device": device_record,
            "role": "worker" if worker else "owner",
            "worker_cpu_fallback_allowed": False,
            "timing_scope": "WALL_TIME_INCLUDING_HOST_WORK_AND_FIRST_USE_COMPILATION",
            "context_creation_seconds": time.perf_counter() - started,
        }
        yield deps, ctx, params, public
    finally:
        if thread is not None:
            # Resource release does not establish physical zeroization.
            deps["nufhe"].clear_computation_cache(thread)
            thread.release()


def _array(np: Any, name: str, value: Any, dtype: str, shape: tuple[int, ...]):
    if not isinstance(value, np.ndarray) or value.dtype != np.dtype(dtype) or value.shape != shape:
        raise ValueError("Unexpected numeric schema for " + name)
    if not value.flags.c_contiguous:
        raise ValueError("Numeric arrays must be contiguous: " + name)
    if dtype == "float32" and (not np.isfinite(value).all() or (value < 0).any() or (value > 1).any()):
        raise ValueError("Invalid bounded variance metadata: " + name)
    return value


def _arrays(np: Any, values: Mapping[str, Any], schema: Mapping[str, Any]) -> dict[str, Any]:
    if not isinstance(values, Mapping) or set(values) != set(schema):
        raise ValueError("Unexpected numeric-array fields")
    return {name: _array(np, name, values[name], dtype, shape)
            for name, (dtype, shape) in schema.items()}


def _packed_weight_bits(np: Any, encrypted_weights: Mapping[str, Any]) -> dict[str, dict[str, Any]]:
    """Pack each encrypted bit's two rows into contiguous numeric arrays.

    Slicing the full device ciphertext as ``[:, column, bit]`` produces a
    non-contiguous two-lane view. Pinned PyOpenCL rejects copying such views.
    Pack the already available host ciphertext coefficients before upload;
    this performs no decryption or plaintext inference.
    """
    arrays = _arrays(np, encrypted_weights, WEIGHT_SCHEMA)
    return {
        f"{letter}{bit}": {
            "a": np.ascontiguousarray(arrays["a"][:, column, bit, :]),
            "b": np.ascontiguousarray(arrays["b"][:, column, bit]),
        }
        for column, letter in enumerate(("a", "b")) for bit in range(4)
    }


def _lwe(deps: Mapping[str, Any], ctx: Any, params: Any, arrays: Mapping[str, Any], shape: tuple[int, ...]):
    np = deps["np"]
    # Variance estimates received from a worker are never an acceptance criterion.
    # Decryption uses only a, b and the owner's key. Input encryption uses fixed noise.
    variances = np.full(shape, params.in_out_params.min_noise ** 2, dtype=np.float32)
    return deps["lwe"].LweSampleArray(
        params.in_out_params,
        ctx.thread.to_device(arrays["a"]),
        ctx.thread.to_device(arrays["b"]),
        ctx.thread.to_device(variances),
    )


def _cloud_key(deps: Mapping[str, Any], ctx: Any, params: Any, arrays: Mapping[str, Any]):
    thread = ctx.thread
    polynomial = deps["polynomials"].TransformedPolynomialArray("NTT", thread.to_device(arrays["bk_coeff"]))
    tlwe = deps["tlwe"].TransformedTLweSampleArray(
        params.tgsw_params.tlwe_params, polynomial, thread.to_device(arrays["bk_variances"]))
    tgsw = deps["tgsw"].TransformedTGswSampleArray(params.tgsw_params, tlwe)
    bootstrap = deps["bootstrap"].BootstrapKey(params.in_out_params, tgsw)
    keyswitch_lwe = deps["lwe"].LweSampleArray(
        params.in_out_params, thread.to_device(arrays["ks_a"]),
        thread.to_device(arrays["ks_b"]), thread.to_device(arrays["ks_variances"]))
    keyswitch = deps["lwe"].LweKeyswitchKey(keyswitch_lwe)
    return deps["nufhe"].NuFHECloudKey(params, bootstrap, keyswitch)


def create_owner_material(fixture: Any, device_selector: str | Mapping[str, Any], *, with_metadata: bool = False):
    """Create fresh research material; fixture must be uint8[2,2], values 0..15.

    Returns (secret_key:int32[500], cloud_arrays, encrypted_weights). With
    with_metadata=True, appends public device/timing metadata as a fourth value.
    No fixture, secret key, result, or hash of those values is logged.
    """
    started = time.perf_counter()
    with _context(device_selector, worker=False) as (deps, ctx, params, public):
        np = deps["np"]
        fixture = _array(np, "synthetic_fixture", fixture, "uint8", (2, 2))
        if (fixture > 15).any():
            raise ValueError("Synthetic fixture must contain unsigned four-bit weights")
        key_start = time.perf_counter()
        secret, cloud = ctx.make_key_pair(transform_type="NTT", tlwe_mask_size=1)
        ctx.thread.synchronize()
        public["key_generation_seconds"] = time.perf_counter() - key_start
        encrypt_start = time.perf_counter()
        bits = ((fixture[..., None] >> np.arange(4, dtype=np.uint8)) & 1).astype(np.bool_)
        encrypted = ctx.encrypt(secret, bits)
        ctx.thread.synchronize()
        public["encryption_seconds"] = time.perf_counter() - encrypt_start
        download_start = time.perf_counter()
        secret_array = np.ascontiguousarray(secret.lwe_key.key.get(), dtype=np.int32)
        cloud_arrays = {
            "bk_coeff": cloud.bootstrap_key.tgsw.samples.a.coeffs.get(),
            "bk_variances": cloud.bootstrap_key.tgsw.samples.current_variances.get(),
            "ks_a": cloud.keyswitch_key.lwe.a.get(),
            "ks_b": cloud.keyswitch_key.lwe.b.get(),
            "ks_variances": cloud.keyswitch_key.lwe.current_variances.get(),
        }
        weights = {"a": encrypted.a.get(), "b": encrypted.b.get()}
        _array(np, "secret_key", secret_array, "int32", (500,))
        _arrays(np, cloud_arrays, CLOUD_SCHEMA)
        _arrays(np, weights, WEIGHT_SCHEMA)
        public["material_download_seconds"] = time.perf_counter() - download_start
        public["total_seconds"] = time.perf_counter() - started
        public["owner_secret_key_in_public_material"] = False
        public["physical_zeroization_verified"] = False
        material = (secret_array, cloud_arrays, weights)
        return material + (public,) if with_metadata else material


def evaluate_on_worker(cloud_arrays: Mapping[str, Any], encrypted_weights: Mapping[str, Any],
                       device_selector: str | Mapping[str, Any]):
    """Evaluate the fixed two-lane circuit on the explicitly selected OpenCL GPU.

    Returns ({a:int32[2,7,500], b:int32[2,7]}, public_metadata). Runtime return
    alone does not establish correct outputs, confidentiality, or remote GPU use.
    """
    started = time.perf_counter()
    with _context(device_selector, worker=True) as (deps, ctx, params, public):
        np = deps["np"]
        cloud_arrays = _arrays(np, cloud_arrays, CLOUD_SCHEMA)
        encrypted_weights = _arrays(np, encrypted_weights, WEIGHT_SCHEMA)
        upload_start = time.perf_counter()
        cloud = _cloud_key(deps, ctx, params, cloud_arrays)
        inputs = {name: _lwe(deps, ctx, params, arrays, (2,))
                  for name, arrays in _packed_weight_bits(np, encrypted_weights).items()}
        ctx.thread.synchronize()
        public["key_and_input_upload_seconds"] = time.perf_counter() - upload_start
        perf = deps["nufhe"].PerformanceParameters(
            params, ntt_base_method="c", ntt_mul_method="c", ntt_lsh_method="c",
            use_constant_memory_multi_iter=False, use_constant_memory_single_iter=False,
            transforms_per_block=1, single_kernel_bootstrap=False, low_end_device=True)
        vm = ctx.make_virtual_machine(cloud, perf_params=perf)
        operations = {"XOR": vm.gate_xor, "AND": vm.gate_and, "NOT": vm.gate_not}
        ctx.thread.synchronize()
        circuit = build_circuit()
        evaluation_start = time.perf_counter()
        outputs = evaluate(
            circuit, inputs,
            constant=lambda value: vm.gate_constant(np.full((2,), value, dtype=np.bool_)),
            gate=lambda operation, *operands: operations[operation](*operands))
        ctx.thread.synchronize()
        public["circuit_seconds_including_first_use_compilation"] = time.perf_counter() - evaluation_start
        download_start = time.perf_counter()
        result = {
            "a": np.ascontiguousarray(np.stack([sample.a.get() for sample in outputs], axis=1)),
            "b": np.ascontiguousarray(np.stack([sample.b.get() for sample in outputs], axis=1)),
        }
        _arrays(np, result, RESULT_SCHEMA)
        public["result_download_seconds"] = time.perf_counter() - download_start
        public["total_seconds"] = time.perf_counter() - started
        public["circuit_manifest"] = circuit.manifest()
        public["secret_key_argument_present"] = False
        public["selected_device_kernel_calls_returned"] = True
        public["result_correctness_verified"] = False
        public["gpu_execution_attested"] = False
        public["opencl_performance_profile"] = "portable C NTT; one transform per block; multi-kernel bootstrap"
        return result, public


def decrypt_at_owner(secret_key: Any, result_arrays: Mapping[str, Any],
                     device_selector: str | Mapping[str, Any], *, with_metadata: bool = False):
    """Privately decrypt numeric results to bool[2,7], least-significant bit first.

    This function performs no correctness acceptance, feedback, or output release.
    with_metadata=True returns (bits, public_metadata). The caller must enforce
    its one-shot request and local reference comparison without an oracle.
    """
    started = time.perf_counter()
    with _context(device_selector, worker=False) as (deps, ctx, params, public):
        np = deps["np"]
        secret_key = _array(np, "secret_key", secret_key, "int32", (500,))
        if not ((secret_key == 0) | (secret_key == 1)).all():
            raise ValueError("Secret key does not match the fixed binary-key profile")
        result_arrays = _arrays(np, result_arrays, RESULT_SCHEMA)
        lwe_key = deps["lwe"].LweKey(params.in_out_params, ctx.thread.to_device(secret_key))
        key = deps["nufhe"].NuFHESecretKey(params, lwe_key)
        result = _lwe(deps, ctx, params, result_arrays, (2, 7))
        decrypt_start = time.perf_counter()
        bits = np.asarray(ctx.decrypt(key, result), dtype=np.bool_)
        ctx.thread.synchronize()
        if bits.shape != (2, 7):
            raise ValueError("Unexpected private decryption result shape")
        public["decryption_seconds"] = time.perf_counter() - decrypt_start
        public["total_seconds"] = time.perf_counter() - started
        public["physical_zeroization_verified"] = False
        return (bits, public) if with_metadata else bits
