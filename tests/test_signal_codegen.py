import json
from pathlib import Path
import subprocess
import sys
import unittest

from monte._cargo import SIGNAL_SAMPLING_BINARY_ENV, prebuilt_binary_override
from monte.signals import (
    Constant,
    Midpoint,
    Number,
    Signal,
    Text,
    generated,
    deserialize_signal,
    registered_signal_types,
    unregister_signal_type,
)
from monte.signals._codegen import generate


class SignalCodegenTests(unittest.TestCase):
    def test_generated_module_is_current(self):
        binary = prebuilt_binary_override(SIGNAL_SAMPLING_BINARY_ENV)
        command = [str(binary)] if binary else [
            "cargo", "run", "-q", "-p", "monte-signal-sampling", "--bin", "signal_sampling", "--",
        ]
        dump = subprocess.check_output(
            [*command, "--describe-signals"], cwd=Path(__file__).resolve().parents[1], text=True,
        )
        expected = generate(json.loads(dump))
        self.assertEqual(Path(generated.__file__).read_text(), expected)

    def test_wrapper_names_cannot_shadow_runtime_symbols(self):
        for name in ("Number", "Signal", "Param", "Any", "overload", "register_signal_type", "super"):
            for position in ("name", "generic", "custom_type"):
                signal = {"name": "Example", "outputs": [{"name": "out", "type": "number"}]}
                schema = {"signals": [signal], "custom_types": []}
                if position == "custom_type":
                    schema["custom_types"].append(name)
                    signal["outputs"][0]["type"] = name
                else:
                    signal[position] = name
                with self.subTest(name=name, position=position), self.assertRaisesRegex(ValueError, name):
                    generate(schema, module="example")

    def test_extension_shares_custom_inputs_and_skips_builtins(self):
        signals = [
            {
                "name": "Midpoint",
                "params": [{"name": "instrument", "type": "instrument"}],
                "outputs": [{"name": "out", "type": "number"}],
            },
            {
                "name": "OrderChanges",
                "doc": "Book changes for two instruments.",
                "params": [{"name": "left", "type": "instrument"}, {"name": "right", "type": "instrument", "default": "EX.B"}],
                "outputs": [{"name": "out", "type": "Changes"}],
            },
            {
                "name": "CountChanges",
                "inputs": [{"name": "changes", "type": "Changes", "kind": "one"}],
                "params": [
                    {"name": "scale", "type": "float", "gt": 0},
                    {"name": "weights", "type": "floats", "default": [1, 2.5]},
                    {"name": "count", "type": "int", "default": 0},
                ],
                "outputs": [{"name": "out", "type": "number"}],
            },
        ]
        source = subprocess.check_output(
            [sys.executable, "-m", "monte.signals._codegen", "--module", "changes"],
            input=json.dumps({"signals": signals, "custom_types": ["Changes"]}), text=True,
        )
        for name in ("OrderChanges", "CountChanges"):
            self.addCleanup(unregister_signal_type, name)
        namespace = {"__name__": __name__}
        exec(source, namespace)
        self.assertNotIn("Midpoint", namespace)
        changes = namespace["OrderChanges"]("KURU.MONUSDC", "EX.B")
        self.assertEqual(changes.left, "KURU1.MONUSDC")
        self.assertEqual(changes.required_instruments, {"KURU1.MONUSDC", "EX.B"})
        self.assertIsInstance(changes, Signal)
        self.assertNotIsInstance(changes, Number)
        counted = namespace["CountChanges"](changes, 2, (1, 2.5))
        self.assertIsInstance(counted, Number)
        self.assertEqual(counted.weights, (1, 2.5))
        self.assertNotIn("weights", counted.params)
        self.assertNotIn("right", changes.params)
        specs = [signal.to_json() for signal in counted.closure()]
        self.assertEqual(deserialize_signal(counted.id, specs), counted)
        self.assertIs(registered_signal_types()["Midpoint"], Midpoint)
        with self.assertRaises(TypeError):
            namespace["CountChanges"](Constant(1), 1, [])
        with self.assertRaises(ValueError):
            namespace["CountChanges"](changes, 0, [])
        with self.assertRaises(ValueError):
            namespace["CountChanges"](changes, 1, [], -1)

    def test_rejects_unknown_settings_and_conflicting_names(self):
        for field in ({"name": "scale", "whole": True}, {"name": "class"}, {"name": "closure"}):
            with self.subTest(field=field), self.assertRaises(ValueError):
                generate({"custom_types": [], "signals": [{
                    "name": "Scale", "params": [{"type": "float", **field}], "outputs": [{"name": "out", "type": "number"}],
                }]})

    def test_constructor_arguments_cannot_hide_an_input_type(self):
        for kind, field in (("number", "Number"), ("text", "Text"), ("Changes", "Changes")):
            for is_input in (True, False):
                with self.subTest(kind=kind, is_input=is_input), self.assertRaisesRegex(ValueError, field):
                    generate({"custom_types": ["Changes"], "signals": [{
                        "name": "Scale",
                        "inputs": [{"name": field if is_input else "x", "kind": "one", "type": kind}],
                        "params": [] if is_input else [{"name": field, "type": "float"}],
                        "outputs": [{"name": "out", "type": "number"}],
                    }]})

    def test_fields_cannot_hide_names_used_by_class_descriptors(self):
        for name in ("Param", "Output", "Sequence", "float", "int", "Changes", "overload", "register_signal_type"):
            with self.subTest(name=name), self.assertRaisesRegex(ValueError, f"conflicting field '{name}'"):
                generate({"custom_types": ["Changes"], "signals": [{
                    "name": "Example",
                    "params": [{"name": name, "type": "int"}, {"name": "weights", "type": "floats"}],
                    "outputs": [{"name": "changes", "type": "Changes"}, {"name": "size", "type": "number"}],
                }]})
        with self.assertRaisesRegex(ValueError, "conflicting field 'Text'"):
            generate({"custom_types": [], "signals": [{
                "name": "Mixed", "outputs": [
                    {"name": "Text", "type": "number"}, {"name": "key", "type": "text"},
                ],
            }]})

    def test_mixed_extension_round_trips_both_outputs(self):
        source = generate({"custom_types": [], "signals": [{
            "name": "Mixed", "outputs": [
                {"name": "count", "type": "number"}, {"name": "key", "type": "text"},
            ],
        }]}, module="mixed")
        self.addCleanup(unregister_signal_type, "Mixed")
        namespace = {"__name__": __name__}
        exec(source, namespace)
        mixed = namespace["Mixed"]()
        for signal in (Midpoint("EX.A"), mixed, mixed.count):
            with self.subTest(signal=signal.name):
                with self.assertRaises(AttributeError):
                    signal.foo = 1
                with self.assertRaises(AttributeError):
                    del signal.__dict__
        for output, expected in (("count", Number), ("key", Text)):
            value = getattr(mixed, output)
            with self.assertRaisesRegex(TypeError, r"id.*closure\(\)"):
                value.to_json()
            self.assertIsInstance(deserialize_signal(value.id, [mixed.to_json()]), expected)

