"""Owner workflow tests with mocked crypto and transport; no OpenCL execution."""
import contextlib
import io
import json
from pathlib import Path
import sys
import tempfile
import types
import unittest
from unittest import mock

import numpy as np


ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
import guardian_macos_handoff as owner
from guardian_fhe_circuit import build_circuit


class OwnerHarness:
    def __init__(self, *, mismatch=False, read_error=None, decrypt_error=None,
                 wait_error=None):
        self.fixture_original = np.array([[2, 7], [11, 13]], dtype=np.uint8)
        self.secret = np.arange(500, dtype=np.int32) % 2
        self.fixture_reference = None
        self.decoded_reference = None
        self.request_keys = None
        self.output = io.StringIO()
        self.read_error = read_error
        self.decrypt_error = decrypt_error
        self.mismatch = mismatch
        self.request_sha = "a" * 64
        self.wait = mock.Mock(side_effect=wait_error)
        self.backend = types.ModuleType("guardian_nufhe_backend")
        self.backend.inspect_devices = mock.Mock(return_value=[{
            "name": "Apple M4", "vendor_id": 16940800,
            "is_gpu": True, "is_cpu": False, "available": True,
            "compiler_available": True, "platform_index": 0, "device_index": 0,
        }])
        self.backend._load_backend = mock.Mock(return_value={"np": np})
        self.backend.create_owner_material = mock.Mock(side_effect=self.create)
        self.backend.decrypt_at_owner = mock.Mock(side_effect=self.decrypt)
        self.wire = types.ModuleType("guardian_handoff_wire")
        self.wire.CIRCUIT_SHA256 = build_circuit().manifest()["circuit_sha256"]
        self.wire.write_bundle = mock.Mock(side_effect=self.write_request)
        self.wire.read_bundle = mock.Mock(side_effect=self.read_response)

    def create(self, fixture, selector, *, with_metadata):
        self.fixture_reference = fixture
        np.testing.assert_array_equal(fixture, self.fixture_original)
        assert with_metadata
        assert selector["expected_name"] == "Apple M4"
        cloud = {name: np.zeros(1, dtype=np.int32) for name in
                 ("bk_coeff", "bk_variances", "ks_a", "ks_b", "ks_variances")}
        weights = {"a": np.zeros((2, 2, 4, 500), dtype=np.int32),
                   "b": np.zeros((2, 2, 4), dtype=np.int32)}
        metadata = {"device": {"name": "Apple M4"},
                    "key_generation_seconds": 1.0, "encryption_seconds": 0.1}
        return self.secret, cloud, weights, metadata

    def write_request(self, path, kind, run_id, arrays):
        assert kind == "request"
        self.request_keys = set(arrays)
        assert all(value is not self.secret and value is not self.fixture_reference
                   for value in arrays.values())
        self.run_id = run_id
        return {"sha256": self.request_sha, "bytes": 98606208}

    def read_response(self, path, kind, *, expected_run_id, expected_request_sha256):
        assert kind == "response"
        assert expected_run_id == self.run_id
        assert expected_request_sha256 == self.request_sha
        assert path.name == "response_" + self.run_id + ".guardian"
        if self.read_error is not None:
            raise self.read_error
        return {}, {"result.a": np.zeros((2, 7, 500), dtype=np.int32),
                    "result.b": np.zeros((2, 7), dtype=np.int32)}, "b" * 64

    def decrypt(self, secret, result, selector, *, with_metadata):
        assert secret is self.secret
        assert with_metadata
        if self.decrypt_error is not None:
            raise self.decrypt_error
        expected = (3 * self.fixture_original[:, 0].astype(np.uint16)
                    + 5 * self.fixture_original[:, 1].astype(np.uint16))
        bits = ((expected[:, None] >> np.arange(7, dtype=np.uint16)) & 1).astype(bool)
        if self.mismatch:
            bits[0, 0] = not bits[0, 0]
        self.decoded_reference = bits
        return bits, {"decryption_seconds": 0.01}

    def run(self):
        with tempfile.TemporaryDirectory() as directory:
            run = Path(directory)
            with contextlib.ExitStack() as stack:
                stack.enter_context(mock.patch.dict(sys.modules, {
                    "guardian_handoff_wire": self.wire,
                    "guardian_nufhe_backend": self.backend,
                }))
                stack.enter_context(mock.patch.object(owner, "check_host"))
                stack.enter_context(mock.patch.object(owner, "wait_for_transfer_confirmation", self.wait))
                stack.enter_context(mock.patch.object(owner.secrets, "randbelow", side_effect=[2, 7, 11, 13]))
                stack.enter_context(contextlib.redirect_stdout(self.output))
                code = owner.run_owner_child(run)
            report = json.loads((run / "owner_child_result.json").read_text())
            ready = json.loads((run / "request_ready.json").read_text())
            return code, report, ready


class OwnerChildTests(unittest.TestCase):
    def assert_cleaned(self, harness, report):
        self.assertTrue(report["HOST_SECRET_ARRAY_LOGICALLY_CLEARED"])
        self.assertTrue((harness.secret == 0).all())
        self.assertTrue((harness.fixture_reference == 0).all())
        if harness.decoded_reference is not None:
            self.assertFalse(harness.decoded_reference.any())

    def test_exact_result_one_response_one_decryption(self):
        h = OwnerHarness()
        code, report, ready = h.run()
        self.assertEqual(code, 0)
        self.assertEqual(report["RESULT"], owner.PASS_RESULT)
        self.assertTrue(report["EXACT_MATCH"])
        self.assertEqual(report["COMPARED_BITS"], 14)
        self.assertEqual(report["COMPARED_OUTPUTS"], 2)
        self.assertEqual(report["MISMATCH_COUNT"], 0)
        self.assertEqual(report["DECRYPTION_ATTEMPTS"], 1)
        h.wire.read_bundle.assert_called_once()
        h.backend.decrypt_at_owner.assert_called_once()
        h.wait.assert_called_once()
        self.assertEqual(h.request_keys, {
            "cloud.bk_coeff", "cloud.bk_variances", "cloud.ks_a",
            "cloud.ks_b", "cloud.ks_variances", "weights.a", "weights.b",
        })
        self.assertFalse(report["SECRET_KEY_INCLUDED_IN_REQUEST"])
        self.assertFalse(report["APPLICATION_SECRET_KEY_FILE_WRITTEN"])
        self.assert_cleaned(h, report)

    def test_wrong_response_binding_prevents_decryption(self):
        h = OwnerHarness(read_error=ValueError("REQUEST_SHA256_MISMATCH"))
        code, report, ready = h.run()
        self.assertEqual(code, 2)
        self.assertEqual(report["RESULT"], "FAILED_OR_UNAVAILABLE")
        self.assertEqual(report["DECRYPTION_ATTEMPTS"], 0)
        self.assertFalse(report["DECRYPTION_RETURNED"])
        self.assertEqual(report["STAGE"], "VALIDATING_SINGLE_RESPONSE")
        h.backend.decrypt_at_owner.assert_not_called()
        self.assert_cleaned(h, report)

    def test_one_bit_mismatch_fails_without_retry(self):
        h = OwnerHarness(mismatch=True)
        code, report, ready = h.run()
        self.assertEqual(code, 2)
        self.assertEqual(report["RESULT"], "FAILED_OR_UNAVAILABLE")
        self.assertFalse(report["EXACT_MATCH"])
        self.assertEqual(report["MISMATCH_COUNT"], 1)
        self.assertEqual(report["OUTPUT_MISMATCH_COUNT"], 1)
        self.assertEqual(report["DECRYPTION_ATTEMPTS"], 1)
        h.backend.decrypt_at_owner.assert_called_once()
        h.wire.read_bundle.assert_called_once()
        self.assert_cleaned(h, report)

    def test_decryption_exception_fails_and_clears_secret(self):
        h = OwnerHarness(decrypt_error=RuntimeError("MOCK_GPU_FAILURE"))
        code, report, ready = h.run()
        self.assertEqual(code, 2)
        self.assertEqual(report["DECRYPTION_ATTEMPTS"], 1)
        self.assertFalse(report["DECRYPTION_RETURNED"])
        h.backend.decrypt_at_owner.assert_called_once()
        self.assert_cleaned(h, report)

    def test_cancellation_before_response_clears_secret(self):
        h = OwnerHarness(wait_error=KeyboardInterrupt())
        code, report, ready = h.run()
        self.assertEqual(code, 2)
        self.assertEqual(report["DECRYPTION_ATTEMPTS"], 0)
        self.assertEqual(report["ERROR"]["type"], "KeyboardInterrupt")
        h.wire.read_bundle.assert_not_called()
        h.backend.decrypt_at_owner.assert_not_called()
        self.assert_cleaned(h, report)

    def test_no_private_plaintext_or_secret_logged(self):
        h = OwnerHarness()
        code, report, ready = h.run()
        combined = h.output.getvalue() + json.dumps(report) + json.dumps(ready)
        self.assertNotIn(str(h.fixture_original.tolist()), combined)
        self.assertNotIn(str(h.fixture_original), combined)
        self.assertNotIn("[41, 98]", combined)
        for forbidden in ("fixture_sha256", "expected_outputs", "plaintext_weights",
                          '"secret_array":', "secret_key_bytes", "expected_sha256"):
            self.assertNotIn(forbidden, combined.lower())


class TransferConfirmationTests(unittest.TestCase):
    def test_enter_confirms_once(self):
        terminal = mock.Mock()
        terminal.isatty.return_value = True
        terminal.readline.return_value = "\n"
        with mock.patch.object(owner.sys, "stdin", terminal), \
             mock.patch.object(owner.select, "select", return_value=([terminal], [], [])), \
             contextlib.redirect_stdout(io.StringIO()):
            owner.wait_for_transfer_confirmation(seconds=10)
        terminal.readline.assert_called_once()

    def test_nonempty_line_cancels(self):
        terminal = mock.Mock()
        terminal.isatty.return_value = True
        terminal.readline.return_value = "cancel\n"
        with mock.patch.object(owner.sys, "stdin", terminal), \
             mock.patch.object(owner.select, "select", return_value=([terminal], [], [])), \
             contextlib.redirect_stdout(io.StringIO()), \
             self.assertRaisesRegex(RuntimeError, "OWNER_SESSION_CANCELLED"):
            owner.wait_for_transfer_confirmation(seconds=10)

    def test_eof_does_not_confirm(self):
        terminal = mock.Mock()
        terminal.isatty.return_value = True
        terminal.readline.return_value = ""
        with mock.patch.object(owner.sys, "stdin", terminal), \
             mock.patch.object(owner.select, "select", return_value=([terminal], [], [])), \
             contextlib.redirect_stdout(io.StringIO()), \
             self.assertRaisesRegex(RuntimeError, "OWNER_TERMINAL_INPUT_CLOSED"):
            owner.wait_for_transfer_confirmation(seconds=10)

    def test_timeout_does_not_confirm(self):
        terminal = mock.Mock()
        terminal.isatty.return_value = True
        with mock.patch.object(owner.sys, "stdin", terminal), \
             mock.patch.object(owner.time, "monotonic", side_effect=[0, 11]), \
             contextlib.redirect_stdout(io.StringIO()), \
             self.assertRaisesRegex(TimeoutError, "OWNER_RESPONSE_WAIT_EXPIRED"):
            owner.wait_for_transfer_confirmation(seconds=10)
        terminal.readline.assert_not_called()


class OwnerParentTests(unittest.TestCase):
    @staticmethod
    def valid_report():
        return {
            "RESULT": owner.PASS_RESULT, "EXACT_MATCH": True,
            "MISMATCH_COUNT": 0, "OUTPUT_MISMATCH_COUNT": 0,
            "COMPARED_BITS": 14, "COMPARED_OUTPUTS": 2,
            "DECRYPTION_ATTEMPTS": 1, "DECRYPTION_RETURNED": True,
            "REQUEST_PREPARED": True, "FHE_MATERIAL_RETURNED": True,
            "KEY_CREATION_ATTEMPTED": True, "ERROR": None,
            "HOST_SECRET_ARRAY_LOGICALLY_CLEARED": True,
            "SECRET_KEY_INCLUDED_IN_REQUEST": False,
            "APPLICATION_SECRET_KEY_FILE_WRITTEN": False,
        }

    def run_parent(self, report, returncode=0):
        child = mock.Mock()
        child.poll.return_value = returncode
        child.returncode = returncode
        with tempfile.TemporaryDirectory() as directory, contextlib.ExitStack() as stack:
            stack.enter_context(mock.patch.object(owner, "check_host"))
            stack.enter_context(mock.patch.object(owner.sys, "argv", ["guardian_macos_handoff.py"]))
            stack.enter_context(mock.patch.object(owner.sys.stdin, "isatty", return_value=True))
            stack.enter_context(mock.patch.object(owner.Path, "home", return_value=Path(directory)))
            stack.enter_context(mock.patch.object(owner.os, "umask"))
            stack.enter_context(mock.patch.object(owner.subprocess, "Popen", return_value=child))
            stack.enter_context(mock.patch.object(owner, "read_public_json", return_value=dict(report)))
            stack.enter_context(contextlib.redirect_stdout(io.StringIO()))
            return owner.main()

    def test_valid_receipt_is_accepted(self):
        self.assertEqual(self.run_parent(self.valid_report()), 0)

    def test_nonzero_child_exit_overrides_pass_receipt(self):
        self.assertEqual(self.run_parent(self.valid_report(), returncode=2), 2)

    def test_zero_compared_bits_must_not_pass(self):
        report = self.valid_report()
        report["COMPARED_BITS"] = 0
        self.assertEqual(self.run_parent(report), 2)

    def test_missing_decryption_return_must_not_pass(self):
        report = self.valid_report()
        report["DECRYPTION_RETURNED"] = False
        self.assertEqual(self.run_parent(report), 2)

    def test_boolean_attempt_count_must_not_pass(self):
        report = self.valid_report()
        report["DECRYPTION_ATTEMPTS"] = True
        self.assertEqual(self.run_parent(report), 2)

    def test_accept_helper_rejects_each_incomplete_or_false_flag(self):
        for field in ("EXACT_MATCH", "DECRYPTION_RETURNED", "REQUEST_PREPARED",
                      "FHE_MATERIAL_RETURNED", "KEY_CREATION_ATTEMPTED",
                      "HOST_SECRET_ARRAY_LOGICALLY_CLEARED"):
            for value in (False, None, 1):
                with self.subTest(field=field, value=value):
                    report = self.valid_report()
                    report[field] = value
                    self.assertFalse(owner.accept_owner_report(report, 0, None))

    def test_accept_helper_rejects_wrong_count_or_boolean_type(self):
        for field, expected in (("COMPARED_BITS", 14), ("COMPARED_OUTPUTS", 2),
                                ("MISMATCH_COUNT", 0), ("OUTPUT_MISMATCH_COUNT", 0),
                                ("DECRYPTION_ATTEMPTS", 1)):
            for value in (expected + 1, True, False, None, float(expected)):
                with self.subTest(field=field, value=value):
                    report = self.valid_report()
                    report[field] = value
                    self.assertFalse(owner.accept_owner_report(report, 0, None))

    def test_accept_helper_rejects_errors_stop_reason_or_nonzero_exit(self):
        report = self.valid_report()
        self.assertTrue(owner.accept_owner_report(report, 0, None))
        for code in (1, 2, None, False, 0.0):
            with self.subTest(code=code):
                self.assertFalse(owner.accept_owner_report(report, code, None))
        self.assertFalse(owner.accept_owner_report(report, 0, "OWNER_CANCELLED"))
        report["ERROR"] = {"type": "RuntimeError", "message": "TEST_FAILURE"}
        self.assertFalse(owner.accept_owner_report(report, 0, None))

    def test_accept_helper_rejects_secret_transfer_or_file_claim(self):
        for field in ("SECRET_KEY_INCLUDED_IN_REQUEST", "APPLICATION_SECRET_KEY_FILE_WRITTEN"):
            for value in (True, None, 0):
                with self.subTest(field=field, value=value):
                    report = self.valid_report()
                    report[field] = value
                    self.assertFalse(owner.accept_owner_report(report, 0, None))

    def test_actual_mocked_child_receipt_passes_parent_helper(self):
        h = OwnerHarness()
        code, report, ready = h.run()
        self.assertTrue(owner.accept_owner_report(report, code, None))


if __name__ == "__main__":
    unittest.main()
