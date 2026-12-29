import json
from pathlib import Path
import subprocess
import sys
import unittest

from monte.signals import (
    BollingerBands,
    BookDiff,
    Constant,
    Midpoint,
    LinearCombination,
    TreeEnsemble,
    Number,
    Signal,
    Text,
    TimeClock,
    generated,
    deserialize_signal,
    registered_signal_types,
    unregister_signal_type,
)
from monte.signals._codegen import generate


class SignalCodegenTests(unittest.TestCase):
    def test_generated_module_is_current(self):
        dump = subprocess.check_output(
            ["cargo", "run", "-q", "-p", "monte-signal-sampling", "--bin", "signal_sampling",
             "--", "--describe-signals"],
            cwd=Path(__file__).resolve().parents[1], text=True,
        )
        expected = generate(json.loads(dump))
        self.assertEqual(Path(generated.__file__).read_text(), expected)

    def test_extension_registers_a_custom_version_of_a_builtin_family(self):
        from importlib.util import module_from_spec, spec_from_file_location
        from tempfile import TemporaryDirectory
        from monte.signals import Hold, PreviousPacket
        from monte.signals._codegen import generate

        signals = [{"name": "TouchSource", "outputs": [{"name": "out", "type": "Touch"}]}]
        for family in ("Hold", "PreviousPacket"):
            inputs = [{"name": "input_signal", "type": "Touch", "kind": "one"}]
            if family == "Hold":
                inputs.append({"name": "update_signal", "type": "number", "kind": "one"})
            signals.append({"name": family + "Touch", "generic": family, "inputs": inputs,
                            "outputs": [{"name": "out", "type": "Touch"}]})
        for signal in signals:
            self.addCleanup(unregister_signal_type, signal["name"])
        with TemporaryDirectory() as tmp:
            path = Path(tmp) / "touch.py"
            path.write_text(generate({"signals": signals, "custom_types": ["Touch"]}, module="touch"))
            spec = spec_from_file_location("touch", path)
            module = module_from_spec(spec)
            spec.loader.exec_module(module)
        held = Hold(module.TouchSource(), 1)
        previous = PreviousPacket(held)
        self.assertIsInstance(held, module.Touch)
        self.assertIsInstance(previous, module.Touch)
        self.assertEqual(held.to_json()["type"], "HoldTouch")
        self.assertEqual(previous.to_json()["type"], "PreviousPacketTouch")
        specs = [node.to_json() for node in previous.closure()]
        self.assertEqual(deserialize_signal(previous.id, specs), previous)

    def test_extension_families_round_trip_each_registered_type(self):
        from importlib.util import module_from_spec, spec_from_file_location
        from tempfile import TemporaryDirectory
        from monte.signals import Integer, Now

        signals = [{"name": "TextSource", "outputs": [{"name": "out", "type": "text"}]}]
        families = {"ExactCopy": ("integer", "text"), "TextCopy": ("text",),
                    "FlexibleCopy": ("text", "number")}
        for family, kinds in families.items():
            for kind in kinds:
                suffix = "" if kind == "number" else kind.title()
                signals.append({
                    "name": family + suffix, "generic": family,
                    "inputs": [{"name": "value", "type": kind, "kind": "one"}],
                    "outputs": [{"name": "out", "type": kind}],
                })
        for signal in signals:
            self.addCleanup(unregister_signal_type, signal["name"])
        with TemporaryDirectory() as tmp:
            path = Path(tmp) / "copies.py"
            path.write_text(generate({"signals": signals, "custom_types": []}, module="copies"))
            spec = spec_from_file_location("copies", path)
            module = module_from_spec(spec)
            spec.loader.exec_module(module)
        inputs = {"integer": (Now(), Integer), "number": (2.5, Number), "text": (module.TextSource(), Text)}
        for family, kinds in families.items():
            constructor = getattr(module, family)
            for kind in kinds:
                with self.subTest(family=family, kind=kind):
                    source, expected = inputs[kind]
                    copy = constructor(value=source)
                    self.assertIsInstance(copy, expected)
                    self.assertEqual(copy.name, family + ("" if kind == "number" else kind.title()))
                    specs = [node.to_json() for node in copy.closure()]
                    self.assertEqual(deserialize_signal(copy.id, specs), copy)
        with self.assertRaises(TypeError):
            module.ExactCopy(1.5)
        with self.assertRaises(TypeError):
            module.TextCopy(Now())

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
        self.assertIn("Changes", namespace["__all__"])
        self.assertNotIn("Changes", registered_signal_types())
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

    def test_integer_limits_are_reported_as_integers(self):
        with self.assertRaisesRegex(ValueError, "^levels must be at least 1$"):
            BookDiff("EX.A", levels=0)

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
        for name in ("Param", "Output", "Sequence", "float", "int", "Changes"):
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
        for signal in (Midpoint("EX.A"), BollingerBands(1, 1, 10, 2), mixed, mixed.count):
            with self.subTest(signal=signal.name):
                with self.assertRaises(AttributeError):
                    signal.foo = 1
                with self.assertRaises(AttributeError):
                    del signal.__dict__
        for output, expected in (("count", Number), ("key", Text)):
            value = getattr(mixed, output)
            self.assertIsInstance(deserialize_signal(value.id, [value.to_json()]), expected)

    def test_whole_floats_and_integers_share_signal_ids(self):
        self.assertEqual(Constant(20).id, Constant(20.0).id)
        integers = LinearCombination([1, -2], [20, 0.5])
        floats = LinearCombination([1.0, -2.0], [20.0, 0.5])
        self.assertEqual(integers.id, floats.id)

    def test_large_floats_keep_their_json_representation(self):
        for value in (1e300, -1e300, float(2**53), -float(2**53)):
            with self.subTest(value=value):
                self.assertEqual(json.dumps(Constant(value).to_json()["value"]), json.dumps(value))
        self.assertIsInstance(Constant(float(2**53 - 1)).value, int)

    def test_model_constructors_validate_during_build_and_deserialization(self):
        with self.assertRaisesRegex(ValueError, "same length"):
            LinearCombination([0.5], [1, 2])
        for model in (LinearCombination([1], [2]), TreeEnsemble([1], [])):
            with self.subTest(model=model.name):
                self.assertIs(registered_signal_types()[model.name], type(model))
                specs = [node.to_json() for node in model.closure()]
                self.assertIsInstance(deserialize_signal(model.id, specs), type(model))
                if isinstance(model, TreeEnsemble):
                    specs[-1]["trees"] = [{
                        "split_indices": [0], "split_conditions": [0], "default_left": [True],
                        "left_children": [0], "right_children": [0],
                    }]
                    with self.assertRaisesRegex(ValueError, "contains a cycle"):
                        deserialize_signal(model.id, specs)
                    error = "split_index 0 out of range"
                else:
                    error = "same length"
                specs[-1]["signals"] = []
                with self.assertRaisesRegex(ValueError, error):
                    deserialize_signal(model.id, specs)

    def test_model_iterables_preserve_ids_without_accepting_mappings(self):
        inputs = [Constant(1)]
        tree = {"split_indices": [0], "split_conditions": [2.0], "left_children": [-1],
                "right_children": [-1], "default_left": [False]}
        self.assertEqual(LinearCombination(iter([2]), inputs).id, LinearCombination([2], inputs).id)
        model = TreeEnsemble(inputs, iter([tree, tree]))
        self.assertEqual(model.id, TreeEnsemble(inputs, [tree, tree]).id)
        self.assertIn("trees=2", model.readable_str())
        self.assertIn("weights=5", LinearCombination([2] * 5, inputs * 5).readable_str())
        for invalid in ("", {}):
            with self.assertRaises(ValueError):
                LinearCombination(invalid, [])
            with self.assertRaises(ValueError):
                TreeEnsemble([], invalid)

    def test_labels_omit_defaults_and_keep_selected_output(self):
        band = BollingerBands(Midpoint("OKX.MONUSDT"), TimeClock(1), Constant(10), Constant(2)).lower
        self.assertEqual(
            band.readable_str(),
            "BollingerBands(input=Midpoint, clock=TimeClock, length=10, num_std=2).lower",
        )
