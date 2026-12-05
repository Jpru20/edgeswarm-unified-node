"""Numeric transport tests; no FHE key creation or GPU execution."""
import hashlib
import json
import os
from pathlib import Path
import struct
import sys
import tempfile
import unittest
import uuid

import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import guardian_handoff_wire as wire


class WireTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.temp = tempfile.TemporaryDirectory()
        cls.root = Path(cls.temp.name)
        cls.run_id = str(uuid.uuid4())
        cls.request_sha = "a" * 64
        cls.response_arrays = {
            name: np.arange(np.prod(shape), dtype=np.dtype(dtype)).reshape(shape)
            for name, (dtype, shape) in wire.RESPONSE_SCHEMA.items()
        }
        cls.response_arrays["result.a"].ravel()[:4] = [-2147483648, -1, 0, 2147483647]
        cls.response = cls.root / "response.guardian"
        cls.written = wire.write_bundle(cls.response, "response", cls.run_id,
                                        cls.response_arrays, cls.request_sha)
        cls.response_bytes = cls.response.read_bytes()

    @classmethod
    def tearDownClass(cls):
        cls.temp.cleanup()

    def path(self):
        return self.root / (str(uuid.uuid4()) + ".guardian")

    def altered(self, mutate_header=None, payload_mutator=None, raw_header=None):
        data = self.response_bytes
        offset = len(wire.MAGIC)
        size = struct.unpack(">I", data[offset:offset+4])[0]
        header = json.loads(data[offset+4:offset+4+size])
        payload = data[offset+4+size:]
        if mutate_header:
            mutate_header(header)
        if raw_header is None:
            raw_header = json.dumps(header, sort_keys=True, separators=(",", ":")).encode("ascii")
        if payload_mutator:
            payload = payload_mutator(payload)
        path = self.path()
        path.write_bytes(wire.MAGIC + struct.pack(">I", len(raw_header)) + raw_header + payload)
        return path

    def test_actual_request_schema_roundtrip(self):
        arrays = {name: np.zeros(shape, dtype=np.dtype(dtype))
                  for name, (dtype, shape) in wire.REQUEST_SCHEMA.items()}
        arrays["cloud.bk_coeff"].ravel()[:3] = [1, 2**32, 2**64 - 2**32]
        arrays["cloud.ks_variances"].fill(np.float32(0.125))
        arrays["weights.a"].ravel()[:4] = [-2147483648, -1, 0, 2147483647]
        path = self.path()
        written = wire.write_bundle(path, "request", self.run_id, arrays)
        header, loaded, digest = wire.read_bundle(path, "request", expected_sha256=written["sha256"],
                                                   expected_run_id=self.run_id)
        self.assertEqual(sum(a.nbytes for a in loaded.values()), wire.REQUEST_NUMERIC_BYTES)
        self.assertEqual(written["bytes"], path.stat().st_size)
        self.assertEqual(written["header"], header)
        self.assertEqual(written["sha256"], digest)
        for name in arrays:
            np.testing.assert_array_equal(loaded[name], arrays[name])
            self.assertTrue(loaded[name].flags.c_contiguous)
            self.assertTrue(loaded[name].flags.writeable)
        # A digest-consistent NaN is still rejected before any GPU consumer.
        metadata = written["header"]
        variances = arrays["cloud.bk_variances"].copy()
        variances.ravel()[0] = np.nan
        metadata["arrays"][1]["sha256"] = hashlib.sha256(memoryview(variances).cast("B")).hexdigest()
        header_bytes = json.dumps(metadata, sort_keys=True, separators=(",", ":")).encode("ascii")
        first_array_bytes = arrays["cloud.bk_coeff"].nbytes
        with path.open("r+b") as stream:
            stream.seek(len(wire.MAGIC) + 4)
            stream.write(header_bytes)
            stream.seek(len(wire.MAGIC) + 4 + len(header_bytes) + first_array_bytes)
            stream.write(memoryview(variances).cast("B"))
        with self.assertRaisesRegex(wire.WireFormatError, "INVALID_VARIANCE_METADATA"):
            wire.read_bundle(path, "request")

    def test_response_digest_from_exact_file_bytes_and_binding(self):
        header, loaded, digest = wire.read_bundle(self.response, "response",
            expected_sha256=self.written["sha256"], expected_run_id=self.run_id,
            expected_request_sha256=self.request_sha)
        self.assertEqual(digest, hashlib.sha256(self.response_bytes).hexdigest())
        self.assertEqual(sum(a.nbytes for a in loaded.values()), wire.RESPONSE_NUMERIC_BYTES)
        self.assertEqual(header["run_id"], self.run_id)
        for name in loaded:
            np.testing.assert_array_equal(loaded[name], self.response_arrays[name])

    def test_big_endian_inputs_encoded_as_little_endian(self):
        arrays = {name: a.astype(">i4") for name, a in self.response_arrays.items()}
        path = self.path()
        wire.write_bundle(path, "response", self.run_id, arrays, self.request_sha)
        self.assertEqual(path.read_bytes(), self.response_bytes)
        _, loaded, _ = wire.read_bundle(path, "response")
        for name in arrays:
            np.testing.assert_array_equal(loaded[name], arrays[name])

    def test_missing_extra_and_secret_fields_rejected(self):
        for name in ("secret_key", "plaintext", "expected_outputs"):
            bad = dict(self.response_arrays)
            bad[name] = np.zeros(500, dtype=np.int32)
            with self.assertRaises(wire.WireFormatError):
                wire.write_bundle(self.path(), "response", self.run_id, bad, self.request_sha)
        bad = dict(self.response_arrays)
        del bad["result.b"]
        with self.assertRaises(wire.WireFormatError):
            wire.write_bundle(self.path(), "response", self.run_id, bad, self.request_sha)

    def test_schema_dtype_shape_and_object_rejected(self):
        for value in (np.zeros((2, 7), dtype=np.float32), np.zeros((14,), dtype=np.int32),
                      np.zeros((2, 7), dtype=object)):
            with self.subTest(dtype=str(value.dtype), shape=value.shape):
                arrays = dict(self.response_arrays, **{"result.b": value})
                with self.assertRaises(wire.WireFormatError):
                    wire.write_bundle(self.path(), "response", self.run_id, arrays, self.request_sha)

    def test_header_schema_and_profile_mutations_rejected(self):
        mutations = [
            lambda h: h.update(secret_key="invalid"),
            lambda h: h.pop("parameter_profile"),
            lambda h: h.update(parameter_profile="arbitrary"),
            lambda h: h.update(circuit_sha256="0" * 64),
            lambda h: h.update(kind="request"),
            lambda h: h.update(public_vector=[5, 3]),
            lambda h: h["arrays"].reverse(),
            lambda h: h["arrays"][0].update(shape=[2, 7, 501]),
            lambda h: h["arrays"][0].update(dtype=">i4"),
            lambda h: h["arrays"][0].update(nbytes=0),
            lambda h: h["arrays"][0].update(filename="/tmp/anything"),
        ]
        for mutation in mutations:
            with self.subTest(mutation=mutations.index(mutation)):
                with self.assertRaises(wire.WireFormatError):
                    wire.read_bundle(self.altered(mutate_header=mutation), "response")

    def test_wrong_run_request_and_bundle_digests_rejected(self):
        for kwargs in ({"expected_run_id": str(uuid.uuid4())},
                       {"expected_request_sha256": "0" * 64},
                       {"expected_sha256": "0" * 64}):
            with self.subTest(kwargs=kwargs):
                with self.assertRaises(wire.WireFormatError):
                    wire.read_bundle(self.response, "response", **kwargs)

    def test_noncanonical_run_and_digest_rejected(self):
        for value in (self.run_id.upper(), str(uuid.uuid1()), "bad", "a" * 8192):
            with self.assertRaises(wire.WireFormatError):
                wire.write_bundle(self.path(), "response", value, self.response_arrays, self.request_sha)
        for value in ("A" * 64, "f" * 63, 1, None):
            with self.assertRaises(wire.WireFormatError):
                wire.write_bundle(self.path(), "response", self.run_id, self.response_arrays, value)

    def test_variances_reject_nan_inf_and_out_of_bounds(self):
        for value in (np.nan, np.inf, -0.1, 1.1):
            array = np.array([value], dtype=np.float32)
            with self.assertRaises(wire.WireFormatError):
                wire._validate_variance(np, "cloud.bk_variances", array)

    def test_duplicate_keys_noncanonical_whitespace_and_float_json_rejected(self):
        raw = json.dumps(self.written["header"], sort_keys=True, separators=(",", ":")).encode()
        for invalid in (b'{"kind":"response",' + raw[1:], b" " + raw,
                        raw.replace(b'"public_vector":[3,5]', b'"public_vector":[3.0,5]')):
            with self.assertRaises(wire.WireFormatError):
                wire.read_bundle(self.altered(raw_header=invalid), "response")

    def test_truncated_extra_and_payload_corruption_rejected(self):
        mutations = [lambda d: d[:-1], lambda d: d + b"x", lambda d: bytes([d[0] ^ 1]) + d[1:]]
        for mutate in mutations:
            with self.assertRaises(wire.WireFormatError):
                wire.read_bundle(self.altered(payload_mutator=mutate), "response")

    def test_header_bomb_and_magic_rejected(self):
        for data in (wire.MAGIC + struct.pack(">I", wire.MAX_HEADER_BYTES + 1) + self.response_bytes[20:],
                     b"x" + self.response_bytes[1:],
                     wire.MAGIC + struct.pack(">I", 0) + self.response_bytes[20:]):
            path = self.path()
            path.write_bytes(data)
            with self.assertRaises(wire.WireFormatError):
                wire.read_bundle(path, "response")

    def test_existing_destination_is_unchanged(self):
        with self.assertRaises(wire.WireFormatError):
            wire.write_bundle(self.response, "response", self.run_id,
                              self.response_arrays, self.request_sha)
        self.assertEqual(self.response.read_bytes(), self.response_bytes)

    def test_links_and_nonregular_input_rejected(self):
        path = self.path()
        try:
            path.symlink_to(self.response)
        except (OSError, NotImplementedError):
            self.skipTest("Symlink unavailable on this test host")
        with self.assertRaises(wire.WireFormatError):
            wire.read_bundle(path, "response")
        with self.assertRaises(wire.WireFormatError):
            wire.read_bundle(self.root, "response")

    @unittest.skipUnless(os.name == "posix", "POSIX permission assertion")
    def test_private_mode_and_no_partial_files(self):
        self.assertEqual(self.response.stat().st_mode & 0o777, 0o600)
        self.assertFalse(list(self.root.glob(".guardian-wire-*")))
        broad = self.root / "broad"
        broad.mkdir(mode=0o755)
        broad.chmod(0o755)
        with self.assertRaises(wire.WireFormatError):
            wire.write_bundle(broad / "response.guardian", "response", self.run_id,
                              self.response_arrays, self.request_sha)


if __name__ == "__main__":
    unittest.main()
