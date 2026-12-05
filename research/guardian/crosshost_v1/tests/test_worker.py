"""CPU-only gates for the worker wrapper; no GPU or FHE execution is claimed."""

import json
from pathlib import Path
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch


ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
import guardian_windows_handoff as worker


DIGEST = "a" * 64
RUN_ID = "13709f8f-e6e2-44d7-ae52-d13a3d540976"


class WorkerTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.run = Path(self.temporary.name)
        self.request = self.run / "request.guardian"
        self.request.write_bytes(b"not read by the test double")
        self.record = {"name": "gfx1035", "vendor_id": 4098, "is_gpu": True,
                       "is_cpu": False, "available": True, "compiler_available": True,
                       "platform_index": 0, "device_index": 0}
        self.device = SimpleNamespace(double_fp_config=63)
        self.api = SimpleNamespace(DeviceParameters=Mock(return_value=SimpleNamespace(
            supports_dtype=Mock(return_value=True))))
        self.deps = {"status": {"scope": "TEST_DOUBLE"}, "np": SimpleNamespace(float64="float64"),
                     "cluda": SimpleNamespace(ocl_api=lambda: self.api)}
        self.backend = SimpleNamespace(
            _load_backend=Mock(return_value=self.deps),
            inspect_devices=Mock(return_value=[self.record]),
            _select_device=Mock(return_value=(self.device, self.record)),
            build_circuit=Mock(return_value=SimpleNamespace(manifest=lambda: {
                "circuit_sha256": worker.EXPECTED_CIRCUIT_SHA256})),
            CLOUD_SCHEMA={name: None for name in ("bk_coeff", "bk_variances", "ks_a", "ks_b", "ks_variances")},
            WEIGHT_SCHEMA={"a": None, "b": None},
            evaluate_on_worker=Mock(return_value=({"a": object(), "b": object()}, {
                "circuit_seconds_including_first_use_compilation": 1.5})),
            create_owner_material=Mock(side_effect=AssertionError("Owner key generation must never run")),
            decrypt_at_owner=Mock(side_effect=AssertionError("Owner decryption must never run")))
        self.arrays = {"cloud." + name: object() for name in self.backend.CLOUD_SCHEMA}
        self.arrays.update({"weights.a": object(), "weights.b": object()})
        self.wire = SimpleNamespace(
            read_bundle=Mock(return_value=({"run_id": RUN_ID}, self.arrays, DIGEST)),
            write_bundle=Mock(return_value={"sha256": "b" * 64, "bytes": 1234, "header": {}}))

    def tearDown(self):
        self.temporary.cleanup()

    def child(self):
        with patch.object(worker, "require_runtime"), patch.object(worker, "load_wire", return_value=self.wire), \
             patch.object(worker, "load_backend", return_value=self.backend):
            code = worker.run_child(self.request, DIGEST, self.run)
        return code, json.loads((self.run / "worker_result.json").read_text())

    def test_digest_gate_precedes_backend_import(self):
        self.wire.read_bundle.side_effect = ValueError("REQUEST_SHA256_MISMATCH")
        with patch.object(worker, "require_runtime"), patch.object(worker, "load_wire", return_value=self.wire), \
             patch.object(worker, "load_backend") as backend_loader:
            code = worker.run_child(self.request, DIGEST, self.run)
        self.assertEqual(code, 2)
        backend_loader.assert_not_called()
        self.wire.write_bundle.assert_not_called()
        report = json.loads((self.run / "worker_result.json").read_text())
        self.assertEqual(report["stage"], "VERIFY_REQUEST_BEFORE_GPU")
        self.assertFalse(report["encrypted_component_evaluated"])

    def test_one_worker_evaluation_without_owner_calls_and_bound_response(self):
        code, report = self.child()
        self.assertEqual(code, 0)
        self.assertEqual(report["result"], worker.PASS_RESULT)
        self.backend.create_owner_material.assert_not_called()
        self.backend.decrypt_at_owner.assert_not_called()
        self.backend.evaluate_on_worker.assert_called_once()
        cloud, weights, selector = self.backend.evaluate_on_worker.call_args.args
        self.assertEqual(set(cloud), set(self.backend.CLOUD_SCHEMA))
        self.assertEqual(set(weights), {"a", "b"})
        self.assertIs(weights["a"], self.arrays["weights.a"])
        self.assertEqual(selector["expected_vendor_id"], 4098)
        self.backend._select_device.assert_called_once_with(self.deps, selector, worker=True)
        self.api.DeviceParameters.assert_called_once_with(self.device)
        self.wire.read_bundle.assert_called_once_with(self.request, "request", expected_sha256=DIGEST)
        args, kwargs = self.wire.write_bundle.call_args
        self.assertEqual(args[:3], (self.run / ("response_" + RUN_ID + ".guardian"), "response", RUN_ID))
        self.assertEqual(set(args[3]), {"result.a", "result.b"})
        self.assertEqual(kwargs, {"request_sha256": DIGEST})
        self.assertFalse(report["secret_key_argument_or_file_accepted"])
        self.assertFalse(report["result_correctness_verified"])
        self.assertFalse(report["gpu_execution_attested"])

    def test_fp64_failure_blocks_evaluation(self):
        self.device.double_fp_config = 0
        code, report = self.child()
        self.assertEqual(code, 2)
        self.assertIn("FP64", report["error"]["message"])
        self.backend.evaluate_on_worker.assert_not_called()
        self.wire.write_bundle.assert_not_called()

    def test_cpu_match_never_becomes_worker_fallback(self):
        self.record["is_cpu"] = True
        code, report = self.child()
        self.assertEqual(code, 2)
        self.assertIn("GPU_REQUIRED", report["error"]["message"])
        self.backend._select_device.assert_not_called()
        self.backend.evaluate_on_worker.assert_not_called()

    def test_changed_local_circuit_blocks_evaluation(self):
        self.backend.build_circuit.return_value = SimpleNamespace(manifest=lambda: {"circuit_sha256": "c" * 64})
        code, report = self.child()
        self.assertEqual(code, 2)
        self.assertEqual(report["error"]["message"], "LOCAL_CIRCUIT_PIN_MISMATCH")
        self.backend.evaluate_on_worker.assert_not_called()

    def test_parent_rechecks_response_binding_and_exit(self):
        response_path = self.run / ("response_" + RUN_ID + ".guardian")
        response_path.write_bytes(b"response")
        report = {"result": worker.PASS_RESULT, "stage": "ENCRYPTED_RESPONSE_WRITTEN",
                  "encrypted_component_evaluated": True, "request_sha256": DIGEST,
                  "secret_key_argument_or_file_accepted": False, "key_generation_called": False,
                  "decryption_called": False, "run_id": RUN_ID,
                  "response": {"path": str(response_path), "bytes": 8, "sha256": "b" * 64}}
        self.wire.read_bundle.return_value = ({}, {}, "b" * 64)
        with patch.object(worker, "load_wire", return_value=self.wire):
            worker.accept_child_response(report, self.run, DIGEST, 0, None)
            self.wire.read_bundle.assert_called_once_with(
                response_path, "response", expected_sha256="b" * 64,
                expected_run_id=RUN_ID, expected_request_sha256=DIGEST)
            with self.assertRaisesRegex(RuntimeError, "CHILD_EXIT"):
                worker.accept_child_response(report, self.run, DIGEST, 2, None)
            report["response"]["path"] = str(self.run / "different.guardian")
            with self.assertRaisesRegex(RuntimeError, "PATH_MISMATCH"):
                worker.accept_child_response(report, self.run, DIGEST, 0, None)

    def test_time_limit_stops_only_owned_child(self):
        output = self.run / "stdout.txt"
        output.write_text("HANDOFF_STAGE=GPU_ENCRYPTED_CIRCUIT_EVALUATION\n")
        child = Mock()
        state = {"code": None}
        child.poll.side_effect = lambda: state["code"]
        child.terminate.side_effect = lambda: state.update(code=-15)
        child.wait.side_effect = lambda timeout: state["code"]
        with patch.object(worker.time, "monotonic", side_effect=[0, 3]), \
             patch.object(worker.time, "sleep"):
            stopped, stage = worker.monitor_child(child, output, time_limit=1)
        self.assertEqual(stopped, "TIME_LIMIT_REACHED")
        self.assertEqual(stage, "GPU_ENCRYPTED_CIRCUIT_EVALUATION")
        child.terminate.assert_called_once()
        child.kill.assert_not_called()

    def test_unresponsive_owned_child_escalates_to_kill(self):
        child = Mock()
        state = {"code": None}
        child.poll.side_effect = lambda: state["code"]
        child.wait.side_effect = [subprocess.TimeoutExpired("owned", 10), -9]
        child.kill.side_effect = lambda: state.update(code=-9)
        self.assertTrue(worker.stop_owned_child(child))
        child.terminate.assert_called_once()
        child.kill.assert_called_once()

    def test_failed_stop_does_not_claim_process_exit(self):
        child = Mock()
        child.poll.return_value = None
        child.wait.side_effect = subprocess.TimeoutExpired("owned", 10)
        self.assertFalse(worker.stop_owned_child(child))
        child.terminate.assert_called_once()
        child.kill.assert_called_once()

    def test_actual_wire_interoperates_with_worker_and_parent_gates(self):
        import numpy as np
        import guardian_handoff_wire as wire
        import guardian_nufhe_backend as backend_schema
        request = self.run / "actual_request.guardian"
        arrays = {"cloud." + name: np.zeros(shape, dtype=dtype)
                  for name, (dtype, shape) in backend_schema.CLOUD_SCHEMA.items()}
        arrays.update({"weights." + name: np.zeros(shape, dtype=dtype)
                       for name, (dtype, shape) in backend_schema.WEIGHT_SCHEMA.items()})
        written = wire.write_bundle(request, "request", RUN_ID, arrays)
        del arrays
        results = {name: np.zeros(shape, dtype=dtype)
                   for name, (dtype, shape) in backend_schema.RESULT_SCHEMA.items()}
        self.backend.evaluate_on_worker.return_value = (results, {})
        with patch.object(worker, "require_runtime"), patch.object(worker, "load_backend", return_value=self.backend):
            code = worker.run_child(request, written["sha256"], self.run)
        self.assertEqual(code, 0)
        report = json.loads((self.run / "worker_result.json").read_text())
        worker.accept_child_response(report, self.run, written["sha256"], 0, None)
        response = Path(report["response"]["path"])
        header, returned, digest = wire.read_bundle(response, "response", expected_run_id=RUN_ID,
                                                    expected_request_sha256=written["sha256"])
        self.assertEqual(header["request_sha256"], written["sha256"])
        self.assertEqual(set(returned), {"result.a", "result.b"})
        self.assertEqual(returned["result.a"].shape, (2, 7, 500))
        self.assertEqual(digest, report["response"]["sha256"])

    def test_sha_argument_accepts_case_but_not_shell_or_short_input(self):
        self.assertEqual(worker.digest_argument("AB" * 32), "ab" * 32)
        for value in ("a" * 63, "a" * 65, "$(anything)", "g" * 64):
            with self.assertRaises(Exception):
                worker.digest_argument(value)


if __name__ == "__main__":
    unittest.main()
