"""Configure pinned Reikna source generation for a dedicated OpenCL process.

This changes Reikna's existing in-memory dtype registry through its reviewed
configuration function; no installed package file or NumPy dtype is changed.
It must run before NuFHE imports or cached structure modules. This process
must not use CUDA. Static file checks are not runtime or driver attestation.
"""
from __future__ import annotations

from copy import deepcopy
import hashlib
from importlib import import_module, metadata, util
from pathlib import Path
import sys
from threading import RLock
from typing import Any


REIKNA_VERSION = "0.8.0"
REIKNA_SDIST_SHA256 = "7e96b53dfa3910069f83b3e085ad7b1ba9391b5ddf744ae3725bf43a7fee6322"
SOURCE_CHECK_SCOPE = "52_KNOWN_REIKNA_PY_AND_MAKO_FILES_ONLY_NOT_RUNTIME_ATTESTATION"

# Populated from the verified official Reikna 0.8.0 source distribution.
# Each entry is (exact byte length, SHA256 of exact source bytes).
REFERENCE_FILES = {
    '__init__.py': (58, '179364d2c75f4e4dc55957fc8c4a2e8045f4bd28c3b242ce443f08c62e0851fa'),
    'algorithms/__init__.py': (692, '20b47538b623e67535e76bba841451db70159739e925151521eab4e0e283f875'),
    'algorithms/predicates.py': (980, 'a2d4feef005d3611d196ae603c5794a719764f5acb83be97be565c533d594ba1'),
    'algorithms/pureparallel.py': (5156, 'f7322ec7e8679c47607b978a1d08eba98bab5c81a28d30aa3e5eb957bd75d256'),
    'algorithms/reduce.mako': (3019, '432b5cfd4b1d0035129de7b589c053f931b31f657c5f35b110382ae6e5492e6a'),
    'algorithms/reduce.py': (6653, 'c21db2178810fcf07be6c0a59b2f836d8ef9be4cbacc9d344735d8161eb68b4c'),
    'algorithms/scan.mako': (4400, 'd09481a44b5091944c3c82d9043ceaa05841a16d011a3c4a382415d8c4712108'),
    'algorithms/scan.py': (7961, '7e873a5ea421d0c300f8fe379006df4c365e8f7d8fe9cf043cf38f07592098d0'),
    'algorithms/transpose.mako': (2415, '2ff4e3d4b034eb8d38d224080b1e9ea9a97b5f0b982e51890246806bc0b3e7ef'),
    'algorithms/transpose.py': (6593, '6ff1cc63b63f9b9ad9ee2417fea4bfec32edb01a565bc95e33b15707524f9bfb'),
    'cbrng/__init__.py': (2565, '10ec3c625458f4553a42978396f7e69334e4d5e3547d0438f68f075d45549f32'),
    'cbrng/bijections.mako': (6597, '9d3e3e316a09fa456435dcffe04bdc0492044304f1205ec5349729f1354fda5a'),
    'cbrng/bijections.py': (10160, '897dfe16c353a29ee80520374a94ad098f52551aba102f4358ad043b5e897d15'),
    'cbrng/cbrng.mako': (1291, '98c173b77e6b4bbacc2d3720db305a285106b514ab0aebb20765ecf239a61c7e'),
    'cbrng/cbrng.py': (4026, 'c43b05834625b09c15f7d0f2a88b1a896073aeb57e1cc979de1d40355fbee153'),
    'cbrng/samplers.mako': (5068, 'bd6dd32708f1f6e48d7c6c9239c83a82d04dd05bf2b840eefb24d64b91e4f7cb'),
    'cbrng/samplers.py': (7610, 'dec14949f3da5c4ff7c988d20b53ea870a378a5c4f14f7dda0c77d4f0615b2d7'),
    'cbrng/tools.py': (4268, 'e1e461e7e0c51c91b05bf9f48aa4c0780b625fd3aa29b8c61774cce4968d1f7f'),
    'cluda/__init__.py': (437, 'f1a40f21d8654bc2fc7457916d3685ac0acb0c518fadaaa88871f2ac8789e97a'),
    'cluda/api.py': (31447, '4ac4add54dbca6aa5e10c8b26a9c4c199b69efdecf457de289810d7fad8efb26'),
    'cluda/api_discovery.py': (1698, 'a1c30634169a47848eebac54183c9ff1cea61b07f0c03c95e0c83361b2fc7bf3'),
    'cluda/api_tools.py': (2676, 'cbed708a6c8bc677793ff09b6a5b87ca8e6dc822e8b2ac442d86d120c77a862f'),
    'cluda/array_helpers.py': (7411, 'c53f470c7c419376d10bb4a1590d1872330547fbe6a81f3fb47ebc45fdaebced'),
    'cluda/cuda.py': (10976, 'fb20e03d86c38bcc9025f9dbf65d5e3bf091cf34503ae13deabaaa7e2224b5ea'),
    'cluda/dtypes.py': (18988, 'ef39f5989510866eb568ca2078d4e266c5f2d5c7586541a50d25d0bebc11dc40'),
    'cluda/functions.mako': (7107, 'b81fabfca852760721476d689a101673f9db21e510ddf96731d9f486c095b886'),
    'cluda/functions.py': (7154, '4a1e1ac056db58a17932162516c9ea1894271b15f283789b83a522984086fe20'),
    'cluda/kernel.mako': (3587, 'cd69e38058dff8682fbc62eb96802c5ae574ba3721c97be58dac86aecb8fef30'),
    'cluda/kernel.py': (6543, '7114a099b60383e79a86a72b73a63d94ebb6ad492ac030e8fe5a87768361db05'),
    'cluda/ocl.py': (8257, '520b8848647f203e7477b90157ad83f3f1c018cd24caf3a0c839622b682f45fe'),
    'cluda/tempalloc.py': (11013, '810b9580b6cbd0e9a787d98c6fd391e04c60d637c7ed3a59893ba714c4713196'),
    'cluda/vsize.mako': (5118, '702908f489163b4f062ba256a422065cb8227d4a34ddd1d6ae90dbc15fb0af17'),
    'cluda/vsize.py': (14896, '2086d81c04326d034c021e5329553658fa822155dac740da540d72e4606a2802'),
    'core/__init__.py': (184, '72de42608f9ad1babbb14b006aa435a5097a827dba2f5f1b645b588ba8ef6b30'),
    'core/computation.py': (25616, '7b38b27080ccf810f7ecff5f086f4a03c78cd9ec047dbe6bac54bfc9f7260120'),
    'core/signature.py': (11099, 'ed586897aacfaa414c01770b9d8a51b6dcef6eb43ec204f52b5dc041b97918ff'),
    'core/transformation.py': (24593, '80f0dead917ff40a5a4dd0fb9cce90e379345f40ebe677ee18dc44261a95fdcf'),
    'core/transformation_modules.py': (8238, 'dbc9108b285169527ec7e223cb71af81e10703722256c4bd54c577969250ca46'),
    'dht.py': (12020, 'ecb9208d99c9b74a9897838f646383d98abe9375e62d44d7151b601dc1badff7'),
    'fft/__init__.py': (243, 'e7060913764d32edadef7d61036db2228ffd56ddb3539e144117229158e5b570'),
    'fft/fft.mako': (33988, '8f48e6d00f56f75d8a0972d3b4ff505348c331b8f5163ee6198f72ad3ac60adf'),
    'fft/fft.py': (24204, '3542d4ea5451d408ed84cd40f719afb0ddcaa01c0c5bda6f42d6931c8f7cc58e'),
    'fft/fftshift.mako': (2445, 'eed9d76be9424af1b2c11321e4d4a29a955dcb73258f1c67845489f0a28db6f1'),
    'fft/fftshift.py': (3541, '12f6173f5f4648e5e916317bf1f34e68469428604145b8b2b1be2fd6f8b795a4'),
    'helpers/__init__.py': (10152, '96a912a2158d800130e18116b7b84271194c284e91b9c9441b83739e81d81b72'),
    'helpers/sortedcollection.py': (11423, '1fc2710c39eaa58d884fb9ee97a9b79ee93dd0e3397decc8febdc1e07ca12876'),
    'linalg/__init__.py': (313, 'abf686b688e6ced0ea5649613590d9516bfa5ed8470f998f2d1951849a640290'),
    'linalg/matrixmul.mako': (3656, '68009b6c90b8174be2403c20a28e1fa82bea800fee06cc7669e53a3755ab5be1'),
    'linalg/matrixmul.py': (5200, 'f7c38e3f61c34d211accfe951db7fbd1941da576dbf726d445fa02dac4705f41'),
    'linalg/norm.py': (1801, 'b50cab5869636cb85b95e65956f3d0993b88744cf66a81c4f2abaac1b13623a4'),
    'transformations.py': (10106, 'a453cd9e8210dbfa7c1a7c4ec4d81d21053b63288d4e1a8ae5754ec1283dcf2a'),
    'version.py': (613, '1d90096e04b8e632d3fb78ed1cac7e531dae61a1655272701d085048c57b2cb7'),
}

EXPECTED_TYPES = {
    "int32": (4, "int"), "uint32": (4, "unsigned int"),
    "int64": (8, "long"), "uint64": (8, "unsigned long"),
}
_LOCK = RLock()
_APPLIED_RECORD: dict[str, Any] | None = None


class OpenCLCodegenError(RuntimeError):
    """The process cannot safely enter or retain this OpenCL codegen profile."""


def _check_source_root(root: Path) -> dict[str, Any]:
    matching = 0
    issues = []
    for relative, (size, expected_hash) in REFERENCE_FILES.items():
        try:
            with (root / relative).open("rb") as handle:
                content = handle.read(size + 1)
            if len(content) != size:
                issues.append({"file": relative, "status": "SIZE_MISMATCH"})
            elif hashlib.sha256(content).hexdigest() != expected_hash:
                issues.append({"file": relative, "status": "SHA256_MISMATCH"})
            else:
                matching += 1
        except OSError:
            issues.append({"file": relative, "status": "SOURCE_UNREADABLE_OR_ABSENT"})
    return {
        "verified": matching == len(REFERENCE_FILES) == 52 and not issues,
        "expected_files": len(REFERENCE_FILES), "matching_files": matching,
        "issues": issues, "scope": SOURCE_CHECK_SCOPE,
        "reference_sdist_sha256": REIKNA_SDIST_SHA256,
        "compiled_bytecode_or_import_hooks_verified": False,
        "numpy_pyopencl_or_driver_attested": False,
    }


def verify_reikna_source_reference() -> dict[str, Any]:
    """Read bounded installed source files without importing Reikna."""
    try:
        distribution = metadata.distribution("reikna")
        version = distribution.version
        root = Path(distribution.locate_file("reikna"))
    except (metadata.PackageNotFoundError, TypeError, OSError):
        return {"verified": False, "expected_files": len(REFERENCE_FILES),
                "matching_files": 0, "issues": [{"status": "REIKNA_DISTRIBUTION_NOT_LOCATED"}],
                "scope": SOURCE_CHECK_SCOPE}
    result = _check_source_root(root)
    result["expected_version"] = REIKNA_VERSION
    result["observed_version"] = version
    if version != REIKNA_VERSION:
        result["verified"] = False
        result["issues"].append({"status": "REIKNA_VERSION_MISMATCH"})
    try:
        spec = util.find_spec("reikna")
        origin_matches = (spec is not None and spec.origin is not None
                          and Path(spec.origin).resolve() == (root / "__init__.py").resolve())
    except (ImportError, ValueError, OSError):
        origin_matches = False
    result["import_origin_matches_distribution"] = origin_matches
    if not origin_matches:
        result["verified"] = False
        result["issues"].append({"status": "REIKNA_IMPORT_ORIGIN_MISMATCH"})
    return result


def _loaded(prefix: str) -> bool:
    return any(name == prefix or name.startswith(prefix + ".") for name in tuple(sys.modules))


def _snapshot(np: Any, dtypes: Any) -> dict[str, Any]:
    return {name: {"numpy_itemsize": int(np.dtype(name).itemsize),
                   "numpy_dtype": np.dtype(name).str,
                   "opencl_ctype": dtypes.ctype(np.dtype(name))}
            for name in EXPECTED_TYPES}


def _mapping_is_expected(snapshot: dict[str, Any]) -> bool:
    return all(snapshot[name]["numpy_itemsize"] == size
               and snapshot[name]["opencl_ctype"] == ctype
               for name, (size, ctype) in EXPECTED_TYPES.items())


def configure_opencl_codegen() -> dict[str, Any]:
    """Select OpenCL fixed-width names before any NuFHE import.

    First use rejects preloaded NuFHE/CUDA and cached structure modules. Later
    calls recheck the selected mapping; they never repair drift or clear caches.
    Callers must use fresh, dedicated OpenCL processes, never mix CUDA into one.
    """
    global _APPLIED_RECORD
    with _LOCK:
        if _loaded("pycuda") or _loaded("reikna.cluda.cuda"):
            raise OpenCLCodegenError("OPENCL_ONLY_PROCESS_CUDA_MODULE_ALREADY_LOADED")
        first_call = _APPLIED_RECORD is None
        if first_call and _loaded("nufhe"):
            raise OpenCLCodegenError("OPENCL_CODEGEN_INITIALIZATION_TOO_LATE_NUFHE_ALREADY_LOADED")
        source_check = verify_reikna_source_reference()
        if not source_check["verified"]:
            raise OpenCLCodegenError("REIKNA_SOURCE_REFERENCE_CHECK_FAILED")
        try:
            np = import_module("numpy")
            dtypes = import_module("reikna.cluda.dtypes")
            distribution = metadata.distribution("reikna")
            expected_dtypes_path = Path(distribution.locate_file("reikna/cluda/dtypes.py")).resolve()
            if Path(dtypes.__file__).resolve() != expected_dtypes_path:
                raise OpenCLCodegenError("REIKNA_DTYPES_IMPORT_ORIGIN_MISMATCH")
            before = _snapshot(np, dtypes)
            if not first_call:
                if not _mapping_is_expected(before) or before != _APPLIED_RECORD["after"]:
                    raise OpenCLCodegenError("OPENCL_CODEGEN_MAPPING_DRIFT")
                result = deepcopy(_APPLIED_RECORD)
                result["idempotent_recheck"] = True
                result["source_verification"] = source_check
                return result
            if dtypes._DTYPE_TO_CTYPE_MODULE:
                raise OpenCLCodegenError("OPENCL_CODEGEN_INITIALIZATION_TOO_LATE_STRUCTURE_CACHE")
            # Existing Reikna 0.8.0 function. OpenCL's long/ulong are 64 bits
            # regardless of the host C ABI; host NumPy dtypes remain untouched.
            dtypes._fill_dtype_registry(respect_windows=False)
            after = _snapshot(np, dtypes)
            if not _mapping_is_expected(after):
                raise OpenCLCodegenError("OPENCL_CODEGEN_EXPECTED_MAPPING_NOT_ESTABLISHED")
            if any(before[name]["numpy_itemsize"] != after[name]["numpy_itemsize"]
                   or before[name]["numpy_dtype"] != after[name]["numpy_dtype"]
                   for name in EXPECTED_TYPES):
                raise OpenCLCodegenError("HOST_NUMPY_DTYPE_CHANGED")
        except OpenCLCodegenError:
            raise
        except Exception as error:
            raise OpenCLCodegenError("OPENCL_CODEGEN_CONFIGURATION_FAILED: " + type(error).__name__) from error
        _APPLIED_RECORD = {
            "profile": "OPENCL_FIXED_WIDTH",
            "configured": True,
            "configuration_function": "reikna.cluda.dtypes._fill_dtype_registry(respect_windows=False)",
            "configured_before_nufhe_import": True,
            "initial_structure_module_cache_empty": True,
            "dedicated_opencl_process_required": True,
            "cuda_supported_in_this_process": False,
            "installed_package_files_modified": False,
            "host_numpy_dtypes_modified": False,
            "numpy_version": str(np.__version__),
            "before": before, "after": after,
            "idempotent_recheck": False,
            "source_verification": source_check,
            "scope": "HOST_SOURCE_GENERATION_CONFIGURATION_NOT_GPU_EXECUTION_OR_ATTESTATION",
        }
        return deepcopy(_APPLIED_RECORD)
