#!/usr/bin/env python3
"""Synthetic owner-only NuFHE test for the existing Apple M4 research Mac.

No production data, no key export, no worker evaluation. Downloads are
content-pinned public dependencies. The disposable environment is separate
from the Swarm app. Python 3.9 is a research-only compatibility choice.
"""
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import platform
import secrets
import subprocess
import sys
import tarfile
import tempfile
import time
import traceback
import zipfile

UPSTREAM = "638e12e931fe39c0a5cd5ee5d271d40084e29b31"
# (filename, PyPI file-directory hash, SHA256). Native wheels are CP39 ARM64.
WHEELS = [
    ("pip-25.3-py3-none-any.whl", "443cd717024885424591d5376220b5e836c2d5293ce2011523c9de23ff7bf068", "9655943313a94722b7774661c21049070f6bbb0a1516bf02f7c8d5d9201514cd"),
    ("setuptools-80.9.0-py3-none-any.whl", "a3dc17031897dae0efacfea57dfd3a82fdd2a2aeb58e0ff71b77b87e44edc772", "062d34222ad13e0cc312a4c02d73f059e86a4acbfbdea8f8f76b28c99f306922"),
    ("wheel-0.45.1-py3-none-any.whl", "0b2c87f3254fd8ffd29e4c02732eee68a83a1d3c346ae39bc6822dcbcb697f2b", "708e7481cc80179af0e556bbf0cc00b8444c7321e2700b8d8580231d13017248"),
    ("numpy-1.26.4-cp39-cp39-macosx_11_0_arm64.whl", "ae8cab03a7c25741f9ebc92684a20125fbc9fc1b8e1e700beb9197d750fdff88", "52b8b60467cd7dd1e9ed082188b4e6bb35aa5cdd01777621a1658910745b90be"),
    ("pyopencl-2023.1.4-cp39-cp39-macosx_11_0_arm64.whl", "d80a84625eeb9636d634e75ac3d019e37b9008aef5e2867c1961651b84c915d3", "e3f5861de88a7d5054cfc8a0f78c42c7b7cd7c65c43a1426a72411111b024658"),
    ("markupsafe-3.0.3-cp39-cp39-macosx_11_0_arm64.whl", "fd2307a2cb9a8045d5f3f0890a8c3bc0859d7a47bfd9a560b563899bec7b72ed", "f71a396b3bf33ecaa1626c255855702aca4d3d9fea5e051b41ac59a9c1c41edc"),
    ("platformdirs-3.11.0-py3-none-any.whl", "56293ec311dc18804409ecf0d2b09caa976f3ae6215559306b5b530004e11156", "e9d171d00af68be50e9202731309c4e658fd8bc76f55c11c7dd760d023bda68e"),
    ("pytools-2023.1.1-py2.py3-none-any.whl", "3d4b4cbe808b38ee25d3c3f1b1b99bde39cef43c30df64416b62e28079404d1b", "53b98e5d6c01a90e343f8be2f5271e94204a210ef3e74fbefa3d47ec7480f150"),
    ("funcsigs-1.0.2-py2.py3-none-any.whl", "69cbf5be453359271714c01b9bd06126eaf2e368f1fddfff30818754b5ac2328", "330cc27ccbf7f1e992e69fef78261dc7c6569012cf397db8d3de0234e6c937ca"),
    ("mako-1.3.10-py3-none-any.whl", "87fb99f81ac72ae23375f22b7afdb7642aba97c00a713c217124420147681a2f", "baef24a52fc4fc514a0887ac600f9f1cff3d82c61d4d700a1fa84d597b88db59"),
    ("typing_extensions-4.12.2-py3-none-any.whl", "269fad63fc0248c5379346306f8668cda6e2e2e9c95e01216d2b8ffd9ff037d0", "04e5ca0351e0f3f85c6853954072df659d0d13fac324d0072316b67d7794700d"),
]
VERSIONS = {
    "numpy": "1.26.4", "pyopencl": "2023.1.4", "reikna": "0.8.0",
    "nufhe": "0.0.3+swarm1", "mako": "1.3.10", "markupsafe": "3.0.3",
    "platformdirs": "3.11.0", "pytools": "2023.1.1", "funcsigs": "1.0.2",
    "typing-extensions": "4.12.2",
}

def require(ok, message):
    if not ok:
        raise RuntimeError(message)

def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()

def stage(name):
    print("MAC_OWNER_STAGE=" + name, flush=True)

def fetch(url, path, expected):
    print("DOWNLOAD=" + path.name, flush=True)
    subprocess.run(["/usr/bin/curl", "-q", "--fail", "--location", "--silent",
                    "--show-error", "--proto", "=https", "--proto-redir", "=https",
                    "--connect-timeout", "15", "--max-time", "180",
                    "--output", str(path), url], check=True, timeout=190)
    require(sha(path) == expected, "DOWNLOAD_SHA256_MISMATCH=" + path.name)
    return path

def unpack_source(archive, dest, root):
    with tarfile.open(archive, "r:gz") as tar:
        members = tar.getmembers()
        require(len(members) <= 500, "ARCHIVE_MEMBER_LIMIT")
        for m in members:
            p = PurePosixPath(m.name)
            require(not p.is_absolute() and ".." not in p.parts and
                    p.parts and p.parts[0] == root and (m.isfile() or m.isdir()),
                    "ARCHIVE_PATH_OR_TYPE_REJECTED")
        require(sum(m.size for m in members) <= 16 * 1024**2, "ARCHIVE_SIZE_LIMIT")
        tar.extractall(dest, members=members)
    return dest / root

def patch_nufhe(root):
    p = root / "nufhe" / "numeric_functions.py"
    require(sha(p) == "6d4c4e0fb9cc41ac75326637d0fceacb0b7c138c745776b338280f2240a24448",
            "NUMERIC_SOURCE_PIN_MISMATCH")
    s = p.read_text(encoding="utf-8")
    s = s.replace("import numpy\n", "import operator\n\nimport numpy\n", 1)
    old = "    return Torus32((phase % mspace_size) * (2**32 // mspace_size))"
    new = """    # Swarm portability change, 2026-12-04: normalize the torus representative
    # before constructing int32, so no out-of-range Python integer reaches a
    # platform-dependent C long conversion. The output dtype remains Torus32.
    phase = operator.index(phase)
    mspace_size = operator.index(mspace_size)
    if mspace_size <= 0:
        raise ValueError("mspace_size must be a positive integer")
    value = (phase % mspace_size) * (2**32 // mspace_size)
    signed_value = value if value < 2**31 else value - 2**32
    return Torus32(signed_value)"""
    require(s.count(old) == 1, "PATCH_ANCHOR_MISMATCH")
    p.write_text(s.replace(old, new), encoding="utf-8")
    require(sha(p) == "5f7005642b0ad32ad771125ba8db684af8eb39d891373754a61453b27e44dbca",
            "SWARM1_PATCH_BYTES_MISMATCH")
    p = root / "setup.py"
    require(sha(p) == "df92fe1717c0e5cb065c07bca7cbdadb0e6cb9755b4d30a8e31b2b87965a77d5",
            "SETUP_SOURCE_PIN_MISMATCH")
    s = p.read_text(encoding="utf-8")
    require(s.count("version='0.0.3'") == 1, "VERSION_ANCHOR_MISMATCH")
    p.write_text(s.replace("version='0.0.3'", "version='0.0.3+swarm1'"), encoding="utf-8")
    require(sha(p) == "44db3cd68e17d8103d807ca63deca726ff0fdb782c556037cd39b0aea972718b",
            "SWARM1_SETUP_BYTES_MISMATCH")

def verify_package(name, source, count):
    from importlib import metadata, util
    root = Path(metadata.distribution(name).locate_file(name)).resolve()
    spec = util.find_spec(name)
    require(spec and Path(spec.origin).resolve() == root / "__init__.py", "IMPORT_ORIGIN_MISMATCH=" + name)
    expected = {p.relative_to(source) for p in source.rglob("*") if p.is_file() and p.suffix in (".py", ".mako")}
    actual = {p.relative_to(root) for p in root.rglob("*") if p.is_file() and p.suffix in (".py", ".mako")}
    require(len(expected) == count and actual == expected, "PACKAGE_SOURCE_INVENTORY_MISMATCH=" + name)
    for p in expected:
        require((source / p).read_bytes() == (root / p).read_bytes(), "PACKAGE_SOURCE_MISMATCH=" + name + "/" + str(p))
    print("SOURCE_MATCH=" + name + ":" + str(count), flush=True)

def owner_test(run):
    from importlib import metadata
    require(sys.prefix != sys.base_prefix and Path(sys.prefix).resolve() == (run / "venv").resolve(),
            "ISOLATED_ENVIRONMENT_REQUIRED")
    for n, v in VERSIONS.items():
        require(metadata.version(n) == v, "DEPENDENCY_VERSION_MISMATCH=" + n)
    verify_package("reikna", run / "reikna-0.8.0" / "reikna", 52)
    verify_package("nufhe", run / ("nufhe-" + UPSTREAM) / "nufhe", 44)
    stage("OPENCL_OWNER_CONTEXT")
    import numpy as np
    import pyopencl as cl
    from reikna.cluda import dtypes
    require("nufhe" not in sys.modules and not dtypes._DTYPE_TO_CTYPE_MODULE, "CODEGEN_INITIALIZATION_TOO_LATE")
    dtypes._fill_dtype_registry(respect_windows=False)
    require(dtypes.ctype(np.dtype("uint64")) == "unsigned long" and
            dtypes.ctype(np.dtype("int64")) == "long", "OPENCL_FIXED_WIDTH_MAPPING_MISMATCH")
    import nufhe
    from reikna import cluda
    from nufhe.numeric_functions import phase_to_t32
    require(int(phase_to_t32(-1, 8)) == -536870912 and int(phase_to_t32(4, 8)) == -2147483648,
            "TORUS_CONVERSION_FAILED")
    devices = [d for p in cl.get_platforms() for d in p.get_devices()
               if d.name.strip() == "Apple M4" and d.type & cl.device_type.GPU
               and not d.type & cl.device_type.CPU and d.available and d.compiler_available]
    require(len(devices) == 1, "EXPECTED_EXACTLY_ONE_AVAILABLE_APPLE_M4_GPU")
    device = devices[0]
    print("SELECTED_GPU=" + device.name.strip(), flush=True)
    print("FP64_ADVERTISED=" + str(bool(device.double_fp_config)), flush=True)
    thread = cluda.ocl_api().Thread(device)
    try:
        ctx = nufhe.Context(thread=thread, rng=nufhe.SecureRNG())
        stage("DISPOSABLE_OWNER_KEY_GENERATION")
        t = time.perf_counter()
        secret, cloud = ctx.make_key_pair(transform_type="NTT", tlwe_mask_size=1)
        thread.synchronize()
        key_seconds = time.perf_counter() - t
        p = secret.params
        require(p.in_out_params.size == 500 and p.ks_decomp_length == 8 and
                p.ks_log2_base == 2 and p.tgsw_params.decomp_length == 2 and
                p.tgsw_params.bs_log2_base == 10 and
                p.tgsw_params.tlwe_params.polynomial_degree == 1024 and
                p.tgsw_params.tlwe_params.mask_size == 1 and
                p.tgsw_params.tlwe_params.transform_type == "NTT",
                "PARAMETER_PROFILE_MISMATCH")
        stage("OWNER_EVALUATION_MATERIAL_SCHEMA_CHECK")
        arrays = {
            "bk_coeff": (cloud.bootstrap_key.tgsw.samples.a.coeffs.get(), "uint64", (500,2,2,2,1024)),
            "bk_variances": (cloud.bootstrap_key.tgsw.samples.current_variances.get(), "float32", (500,2,2)),
            "ks_a": (cloud.keyswitch_key.lwe.a.get(), "int32", (1024,8,4,500)),
            "ks_b": (cloud.keyswitch_key.lwe.b.get(), "int32", (1024,8,4)),
            "ks_variances": (cloud.keyswitch_key.lwe.current_variances.get(), "float32", (1024,8,4)),
        }
        total_bytes = 0
        for name, (value, dtype, shape) in arrays.items():
            require(value.dtype == np.dtype(dtype) and value.shape == shape and value.flags.c_contiguous,
                    "ARRAY_SCHEMA_MISMATCH=" + name)
            if dtype == "float32":
                require(np.isfinite(value).all() and (value >= 0).all() and (value <= 1).all(),
                        "VARIANCE_METADATA_INVALID=" + name)
            total_bytes += value.nbytes
        del arrays
        stage("OWNER_LOCAL_ENCRYPTION_DECRYPTION")
        # A deliberately mixed bit fixture; no plaintext or key printed.
        fixture = np.array([secrets.randbelow(16) for _ in range(4)], dtype=np.uint8).reshape(2,2)
        fixture[0,0], fixture[0,1] = 0, 15
        bits = ((fixture[..., None] >> np.arange(4, dtype=np.uint8)) & 1).astype(np.bool_)
        t = time.perf_counter()
        encrypted = ctx.encrypt(secret, bits)
        thread.synchronize()
        encryption_seconds = time.perf_counter() - t
        require(encrypted.a.shape == (2,2,4,500) and encrypted.b.shape == (2,2,4),
                "CIPHERTEXT_SHAPE_MISMATCH")
        t = time.perf_counter()
        decoded = np.asarray(ctx.decrypt(secret, encrypted))
        thread.synchronize()
        decryption_seconds = time.perf_counter() - t
        require(decoded.dtype == np.dtype("bool") and decoded.shape == bits.shape, "DECODE_SCHEMA_MISMATCH")
        mismatches = int(np.count_nonzero(decoded != bits))
        require(mismatches == 0, "ROUNDTRIP_MISMATCHES=" + str(mismatches))
        fixture.fill(0)
        bits.fill(False)
        decoded.fill(False)
        result = {
            "RESULT": "PASS_MAC_OWNER_LOCAL_ROUNDTRIP",
            "COMPARED_BITS": 16, "MISMATCH_COUNT": mismatches,
            "EVALUATION_KEY_BYTES": total_bytes, "KEY_GENERATION_SECONDS": key_seconds,
            "ENCRYPTION_SECONDS": encryption_seconds, "DECRYPTION_SECONDS": decryption_seconds,
            "SECRET_KEY_EXPORTED": False, "WORKER_EVALUATION_TESTED": False,
            "HOST_SEPARATION_TESTED": False, "PHYSICAL_ZEROIZATION_VERIFIED": False,
            "PRODUCTION_KEY_RELEASE": "DENIED",
        }
    finally:
        nufhe.clear_computation_cache(thread)
        thread.release()
    print(json.dumps(result, indent=2, sort_keys=True), flush=True)
    (run / "owner_result.json").write_text(json.dumps(result, indent=2, sort_keys=True) + "\n")
    return 0

def setup_and_run():
    require(sys.platform == "darwin" and platform.machine() == "arm64" and
            sys.version_info[:2] == (3,9), "NATIVE_MAC_CPYTHON_3_9_REQUIRED")
    base = Path.home() / "swarm-guardian-research"
    base.mkdir(exist_ok=True)
    run = Path(tempfile.mkdtemp(prefix="mac_owner_functional_", dir=str(base)))
    print("RUN_DIR=" + str(run), flush=True)
    env = {k:v for k,v in os.environ.items() if not k.upper().startswith(("PYTHON","PIP_","VIRTUAL_ENV"))}
    env["PIP_CONFIG_FILE"] = os.devnull
    env["PYTHONDONTWRITEBYTECODE"] = "1"
    try:
        stage("HASH_PINNED_DEPENDENCY_DOWNLOAD")
        wheels = []
        for name, directory, digest in WHEELS:
            url = "https://files.pythonhosted.org/packages/" + directory[:2] + "/" + directory[2:4] + "/" + directory[4:] + "/" + name
            wheels.append(fetch(url, run / name, digest))
        reikna = fetch("https://files.pythonhosted.org/packages/ef/d5/ee808ac429913649c80c8ebf7855343344b6c9744ed451548ccbe2ce803a/reikna-0.8.0.tar.gz",
                       run / "reikna-0.8.0.tar.gz", "7e96b53dfa3910069f83b3e085ad7b1ba9391b5ddf744ae3725bf43a7fee6322")
        original = fetch("https://codeload.github.com/nucypher/nufhe/tar.gz/" + UPSTREAM,
                         run / "nufhe-upstream.tar.gz", "e99ae9d70f621c593c7fd70f43a6377a34d5cac568777a935ff06f6cb7d3ced0")
        rroot = unpack_source(reikna, run, "reikna-0.8.0")
        nroot = unpack_source(original, run, "nufhe-" + UPSTREAM)
        patch_nufhe(nroot)
        stage("ISOLATED_ENVIRONMENT_SETUP")
        subprocess.run([sys.executable, "-B", "-I", "-m", "venv", "--without-pip", str(run / "venv")],
                       check=True, timeout=120, env=env)
        python = run / "venv" / "bin" / "python"
        # Bootstrap from a verified wheel, without depending on Xcode's ensurepip.
        bootstrap = run / "pip_bootstrap"
        with zipfile.ZipFile(wheels[0]) as z:
            z.extractall(bootstrap)
        pip_flags = ["--isolated", "--disable-pip-version-check", "--no-cache-dir", "--no-input"]
        subprocess.run([str(python), "-B", "-I", "-c",
                        "import sys,runpy;sys.path.insert(0,sys.argv.pop(1));runpy.run_module('pip',run_name='__main__')",
                        str(bootstrap)] + pip_flags + ["install","--no-index","--no-deps","--ignore-installed"] +
                       [str(p) for p in wheels], check=True, timeout=300, env=env, cwd=run)
        subprocess.run([str(python), "-B", "-I", "-m", "pip"] + pip_flags +
                       ["install","--no-index","--no-deps","--no-build-isolation",str(rroot),str(nroot)],
                       check=True, timeout=300, env=env, cwd=run)
        subprocess.run([str(python), "-B", "-I", "-m", "pip"] + pip_flags + ["check"],
                       check=True, timeout=60, env=env, cwd=run)
        print("MAC_OWNER_VENV=" + str(run / "venv"), flush=True)
        stage("OWNER_FUNCTIONAL_TEST")
        subprocess.run([str(python), "-B", "-I", str(Path(__file__).resolve()), "--owner-child", str(run)],
                       check=True, timeout=900, env=env, cwd=run)
        return 0
    except Exception as e:
        print("MAC_OWNER_RESULT=FAILED_OR_UNAVAILABLE", flush=True)
        print("ERROR_TYPE=" + type(e).__name__ + " ERROR=" + str(e), flush=True)
        return 2

if __name__ == "__main__":
    try:
        if len(sys.argv) == 3 and sys.argv[1] == "--owner-child":
            code = owner_test(Path(sys.argv[2]).resolve())
        else:
            code = setup_and_run()
    except Exception:
        traceback.print_exc()
        code = 2
    raise SystemExit(code)
