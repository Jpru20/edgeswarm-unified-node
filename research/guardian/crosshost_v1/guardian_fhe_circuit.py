#!/usr/bin/env python3
"""Fixed Boolean circuit for a synthetic encrypted-weight component.

Function: Y = W * (3, 5), with W a 2-by-2 matrix of unsigned four-bit weights.
Each output is unsigned and seven bits wide. The largest result is 120.

The same row circuit evaluates both rows when each wire contains a backend
object holding two lanes. The opaque backend callbacks can operate on GPU
ciphertext arrays; this module itself performs no encryption or GPU execution.

This program's self-test uses public synthetic plaintexts. It validates only
the circuit and input/output encoding, not any cryptographic implementation.
"""

from __future__ import annotations

import argparse
from collections import Counter
from dataclasses import dataclass
import hashlib
import json
from typing import Any, Callable, Mapping, Sequence


INPUT_LABELS = tuple(f"{column}{bit}" for column in ("a", "b") for bit in range(4))
ALLOWED_GATES = {"XOR": 2, "AND": 2, "NOT": 1}
PUBLIC_VECTOR = (3, 5)
OUTPUT_BITS = 7
LANES = 2
MAXIMUM_OUTPUT = 120


@dataclass(frozen=True)
class Node:
    wire: str
    operation: str
    arguments: tuple[str, ...] = ()
    input_label: str | None = None
    constant: bool | None = None

    def as_dict(self) -> dict[str, Any]:
        value: dict[str, Any] = {
            "wire": self.wire,
            "operation": self.operation,
            "arguments": list(self.arguments),
        }
        if self.input_label is not None:
            value["input_label"] = self.input_label
        if self.constant is not None:
            value["constant"] = self.constant
        return value


@dataclass(frozen=True)
class Circuit:
    nodes: tuple[Node, ...]
    outputs: tuple[str, ...]

    def validate(self) -> None:
        known: set[str] = set()
        labels: list[str] = []
        for node in self.nodes:
            if node.wire in known or not node.wire:
                raise ValueError("Every circuit wire must have a unique nonempty name")
            if node.operation == "INPUT":
                if node.arguments or node.input_label is None or node.constant is not None:
                    raise ValueError("Malformed input node")
                labels.append(node.input_label)
            elif node.operation == "CONST":
                if node.arguments or node.input_label is not None or type(node.constant) is not bool:
                    raise ValueError("Malformed constant node")
            elif node.operation in ALLOWED_GATES:
                if (len(node.arguments) != ALLOWED_GATES[node.operation]
                        or node.input_label is not None or node.constant is not None
                        or not all(argument in known for argument in node.arguments)):
                    raise ValueError("Gate must use the correct arity and earlier wires")
            else:
                raise ValueError("Unsupported gate operation")
            known.add(node.wire)
        if tuple(labels) != INPUT_LABELS:
            raise ValueError("Circuit must contain the eight expected input labels once")
        if len(self.outputs) != OUTPUT_BITS or not all(wire in known for wire in self.outputs):
            raise ValueError("Circuit must expose exactly seven known output wires")

    def specification(self) -> dict[str, Any]:
        self.validate()
        return {
            "schema": "swarm.guardian.boolean-circuit.v1",
            "function": "row_result = 3*a + 5*b",
            "private_operand_bits": 4,
            "private_operand_signed": False,
            "public_vector": list(PUBLIC_VECTOR),
            "lanes": LANES,
            "bit_order": "least_significant_first",
            "input_labels": list(INPUT_LABELS),
            "output_bits": OUTPUT_BITS,
            "maximum_output": MAXIMUM_OUTPUT,
            "nodes": [node.as_dict() for node in self.nodes],
            "output_wires": list(self.outputs),
        }

    def canonical_bytes(self) -> bytes:
        return json.dumps(self.specification(), sort_keys=True, separators=(",", ":")).encode("ascii")

    def manifest(self) -> dict[str, Any]:
        self.validate()
        depth: dict[str, int] = {}
        counts = Counter(node.operation for node in self.nodes)
        for node in self.nodes:
            depth[node.wire] = (1 + max(depth[wire] for wire in node.arguments)) if node.arguments else 0
        return {
            "schema": "swarm.guardian.boolean-circuit-manifest.v1",
            "circuit_sha256": hashlib.sha256(self.canonical_bytes()).hexdigest(),
            "weights_shape": [LANES, 2],
            "private_weight_bits": 4,
            "public_vector": list(PUBLIC_VECTOR),
            "output_shape_bits": [OUTPUT_BITS, LANES],
            "bit_order": "least_significant_first",
            "input_labels": list(INPUT_LABELS),
            "output_wires": list(self.outputs),
            "node_count": len(self.nodes),
            "gate_counts": {gate: counts[gate] for gate in ALLOWED_GATES},
            "gate_calls_for_both_rows_with_two_lane_backend": sum(counts[gate] for gate in ALLOWED_GATES),
            "logical_gate_evaluations_across_two_rows": LANES * sum(counts[gate] for gate in ALLOWED_GATES),
            "constant_wire_count": counts["CONST"],
            "logical_gate_depth": max(depth[wire] for wire in self.outputs),
            "output_gate_depths": [depth[wire] for wire in self.outputs],
            "maximum_output": MAXIMUM_OUTPUT,
            "circuit_depends_on_private_values": False,
            "is_gpu_execution": False,
            "is_cryptographic_implementation": False,
            "scope": "Fixed Boolean function and gate accounting only",
        }


class _Builder:
    """Public circuit construction with constant folding and common subexpressions."""

    def __init__(self) -> None:
        self.nodes: list[Node] = []
        self.by_wire: dict[str, Node] = {}
        self.memo: dict[tuple[Any, ...], str] = {}

    def _append(self, operation: str, arguments: tuple[str, ...] = (),
                *, input_label: str | None = None, constant: bool | None = None) -> str:
        key = (operation, arguments, input_label, constant)
        if key in self.memo:
            return self.memo[key]
        wire = f"w{len(self.nodes):03d}"
        node = Node(wire, operation, arguments, input_label, constant)
        self.nodes.append(node)
        self.by_wire[wire] = node
        self.memo[key] = wire
        return wire

    def input(self, label: str) -> str:
        return self._append("INPUT", input_label=label)

    def constant(self, value: bool) -> str:
        return self._append("CONST", constant=value)

    def invert(self, a: str) -> str:
        node = self.by_wire[a]
        if node.operation == "CONST":
            return self.constant(not node.constant)
        if node.operation == "NOT":
            return node.arguments[0]
        return self._append("NOT", (a,))

    def xor(self, a: str, b: str) -> str:
        if a == b:
            return self.constant(False)
        for left, right in ((a, b), (b, a)):
            node = self.by_wire[left]
            if node.operation == "CONST":
                return self.invert(right) if node.constant else right
        return self._append("XOR", tuple(sorted((a, b))))

    def and_(self, a: str, b: str) -> str:
        if a == b:
            return a
        for left, right in ((a, b), (b, a)):
            node = self.by_wire[left]
            if node.operation == "CONST":
                return right if node.constant else left
        return self._append("AND", tuple(sorted((a, b))))

    def add(self, a: Sequence[str], b: Sequence[str], width: int) -> tuple[str, ...]:
        zero = self.constant(False)
        carry = zero
        out: list[str] = []
        for bit in range(width):
            left = a[bit] if bit < len(a) else zero
            right = b[bit] if bit < len(b) else zero
            partial = self.xor(left, right)
            out.append(self.xor(partial, carry))
            if bit + 1 < width:
                # The two carry terms are disjoint, hence XOR equals OR.
                carry = self.xor(self.and_(left, right), self.and_(partial, carry))
        return tuple(out)

    def finish(self, outputs: tuple[str, ...]) -> Circuit:
        reachable: set[str] = set()
        pending = list(outputs)
        while pending:
            wire = pending.pop()
            if wire not in reachable:
                reachable.add(wire)
                pending.extend(self.by_wire[wire].arguments)
        circuit = Circuit(tuple(node for node in self.nodes if node.wire in reachable), outputs)
        circuit.validate()
        return circuit


def build_circuit() -> Circuit:
    """Build once from public dimensions/constants, never from private weights."""
    builder = _Builder()
    a = tuple(builder.input(f"a{bit}") for bit in range(4))
    b = tuple(builder.input(f"b{bit}") for bit in range(4))
    zero = builder.constant(False)
    three_a = builder.add(a, (zero,) + a, 6)
    five_b = builder.add(b, (zero, zero) + b, 7)
    return builder.finish(builder.add(three_a, five_b, OUTPUT_BITS))


def evaluate(circuit: Circuit, inputs: Mapping[str, Any], *,
             constant: Callable[[bool], Any], gate: Callable[..., Any]) -> tuple[Any, ...]:
    """Evaluate with opaque backend objects, using a fixed public gate schedule.

    Input keys must be a0..a3,b0..b3. Each backend object represents one bit
    position over both rows, e.g. a two-element NuFHE ciphertext array.
    ``gate("XOR", left, right)`` and ``gate("AND", left, right)`` produce
    new backend objects; NOT is supported for future constant-folded circuits.
    No Python truth-value operation is applied to an opaque backend object.
    """
    circuit.validate()
    if set(inputs) != set(INPUT_LABELS):
        raise ValueError("Expected exactly the eight named input bit wires")
    values: dict[str, Any] = {}
    for node in circuit.nodes:
        if node.operation == "INPUT":
            values[node.wire] = inputs[node.input_label]
        elif node.operation == "CONST":
            values[node.wire] = constant(node.constant)
        else:
            values[node.wire] = gate(node.operation, *(values[wire] for wire in node.arguments))
    return tuple(values[wire] for wire in circuit.outputs)


def _validate_weights(weights: Sequence[Sequence[int]]) -> None:
    if not isinstance(weights, (tuple, list)) or len(weights) != LANES:
        raise ValueError("Expected exactly two weight rows")
    for row in weights:
        if not isinstance(row, (tuple, list)) or len(row) != 2:
            raise ValueError("Expected exactly two weights per row")
        if any(type(value) is not int or not 0 <= value <= 15 for value in row):
            raise ValueError("Each synthetic weight must be an integer from zero through fifteen")


def encode_weights(weights: Sequence[Sequence[int]]) -> dict[str, tuple[bool, bool]]:
    """Owner-side bit encoding. Call before encryption, never on a worker."""
    _validate_weights(weights)
    return {
        f"{column_label}{bit}": tuple(bool((weights[row][column_index] >> bit) & 1) for row in range(LANES))
        for column_index, column_label in enumerate(("a", "b"))
        for bit in range(4)
    }


def decode_outputs(outputs: Sequence[Sequence[bool]]) -> tuple[int, int]:
    """Owner-side decoding of exactly seven already-decrypted two-lane bits."""
    if not isinstance(outputs, (tuple, list)) or len(outputs) != OUTPUT_BITS:
        raise ValueError("Expected exactly seven output bit positions")
    for bit_pair in outputs:
        if (not isinstance(bit_pair, (tuple, list)) or len(bit_pair) != LANES
                or any(type(bit) is not bool for bit in bit_pair)):
            raise ValueError("Each decrypted output bit position must contain exactly two Boolean values")
    decoded = tuple(sum(int(outputs[bit][row]) << bit for bit in range(OUTPUT_BITS)) for row in range(LANES))
    if any(value > MAXIMUM_OUTPUT for value in decoded):
        raise ValueError("Decoded result is outside the public function's output range")
    return decoded


def plaintext_reference(weights: Sequence[Sequence[int]]) -> tuple[int, int]:
    _validate_weights(weights)
    return tuple(3 * row[0] + 5 * row[1] for row in weights)


def _plaintext_gate(operation: str, *operands: tuple[bool, bool]) -> tuple[bool, bool]:
    if operation == "XOR":
        return tuple(a != b for a, b in zip(*operands))
    if operation == "AND":
        return tuple(a and b for a, b in zip(*operands))
    if operation == "NOT":
        return tuple(not a for a in operands[0])
    raise ValueError("Unsupported plaintext gate")


def plaintext_evaluate(weights: Sequence[Sequence[int]], circuit: Circuit | None = None) -> tuple[int, int]:
    """Public synthetic validation only; this is not encrypted inference."""
    selected = build_circuit() if circuit is None else circuit
    outputs = evaluate(selected, encode_weights(weights),
                       constant=lambda value: (value, value), gate=_plaintext_gate)
    return decode_outputs(outputs)


def self_test() -> dict[str, Any]:
    circuit = build_circuit()
    row_cases = [set(), set()]
    tested = 0
    for a in range(16):
        for b in range(16):
            # Both lanes independently cover every four-bit operand pair.
            weights = ((a, b), ((a + 7) % 16, (b + 11) % 16))
            observed = plaintext_evaluate(weights, circuit)
            expected = plaintext_reference(weights)
            if observed != expected:
                raise AssertionError(f"Circuit mismatch for public synthetic fixture {weights}")
            if any(not 0 <= value <= MAXIMUM_OUTPUT for value in observed):
                raise AssertionError("Output range mismatch")
            for row, pair in enumerate(weights):
                row_cases[row].add(pair)
            tested += 1
    if [len(cases) for cases in row_cases] != [256, 256]:
        raise AssertionError("Exhaustive per-row coverage mismatch")

    malformed_weights = (
        ((-1, 0), (0, 0)), ((16, 0), (0, 0)), ((True, 0), (0, 0)),
        ((1.0, 0), (0, 0)), ((0, 0),), ((0, 0, 0), (0, 0)), "0000",
    )
    malformed_outputs = (
        [(False, False)] * 6,
        [(False, False)] * 8,
        [(False, False)] * 6 + [(False,)],
        [(False, False)] * 6 + [(0, 1)],
        [(True, True)] * 7,
    )
    rejected = 0
    for bad in malformed_weights:
        try:
            encode_weights(bad)
        except ValueError:
            rejected += 1
        else:
            raise AssertionError("Malformed weights were accepted")
    for bad in malformed_outputs:
        try:
            decode_outputs(bad)
        except ValueError:
            rejected += 1
        else:
            raise AssertionError("Malformed output encoding was accepted")

    class _Opaque:
        def __bool__(self) -> bool:
            raise AssertionError("Circuit evaluator inspected an opaque private value")

    opaque = _Opaque()
    schedule: list[str] = []

    def record_gate(operation: str, *operands: Any) -> _Opaque:
        if any(operand is not opaque for operand in operands):
            raise AssertionError("Opaque callback argument mismatch")
        schedule.append(operation)
        return opaque

    opaque_outputs = evaluate(circuit, {label: opaque for label in INPUT_LABELS},
                              constant=lambda value: opaque, gate=record_gate)
    if any(value is not opaque for value in opaque_outputs):
        raise AssertionError("Opaque callback output mismatch")
    if schedule != [node.operation for node in circuit.nodes if node.operation in ALLOWED_GATES]:
        raise AssertionError("Fixed callback schedule mismatch")
    if build_circuit().canonical_bytes() != circuit.canonical_bytes():
        raise AssertionError("Circuit construction is not deterministic")
    return {
        "result": "PASS",
        "two_lane_cases": tested,
        "exhaustive_operand_pairs_per_row": [len(cases) for cases in row_cases],
        "checked_row_outputs": tested * LANES,
        "invalid_encodings_rejected": rejected,
        "opaque_backend_no_value_inspection": True,
        "fixed_schedule_gate_calls": len(schedule),
        "is_gpu_execution": False,
        "is_encryption_test": False,
        "scope": "Plaintext truth-table, fixed-schedule and encoding validation only",
    }


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--specification", action="store_true", help="Include every circuit wire in the JSON output")
    parser.add_argument("--self-test", action="store_true", help="Exhaustively validate the public synthetic circuit")
    args = parser.parse_args()
    circuit = build_circuit()
    result: dict[str, Any] = {"circuit": circuit.manifest()}
    if args.specification:
        result["specification"] = circuit.specification()
    if args.self_test:
        result["self_test"] = self_test()
    print(json.dumps(result, indent=2, sort_keys=True))


if __name__ == "__main__":
    main()
