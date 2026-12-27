import json
from pathlib import Path
import subprocess
import sys
from typing import Literal, get_type_hints
import unittest

from monte.signals import (
    BollingerBand,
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

    def test_extension_shares_custom_inputs_and_skips_builtins(self):
        signals = [
            {
                "name": "Midpoint",
                "params": [{"name": "instrument", "type": "instrument"}],
                "outputs": {"type": "number"},
            },
            {
                "name": "OrderChanges",
                "doc": "Book changes for two instruments.",
                "params": [{"name": "left", "type": "instrument"}, {"name": "right", "type": "instrument"}],
                "outputs": {"type": "Changes"},
            },
            {
                "name": "CountChanges",
                "inputs": [{"name": "changes", "type": "Changes", "kind": "one"}],
                "params": [
                    {"name": "scale", "type": "float", "gt": 0},
                    {"name": "weights", "type": "floats"},
                    {"name": "count", "type": "int", "default": 0},
                ],
                "outputs": {"type": "number"},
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
                    "name": "Scale", "params": [{"type": "float", **field}], "outputs": {"type": "number"},
                }]})

    def test_mixed_extension_round_trips_both_outputs(self):
        source = generate({"custom_types": [], "signals": [{
            "name": "Mixed", "outputs": {"key": "output", "choices": [
                {"name": "count", "type": "number"}, {"name": "key", "type": "text"},
            ]},
        }]}, module="mixed")
        self.addCleanup(unregister_signal_type, "Mixed")
        namespace = {"__name__": __name__}
        exec(source, namespace)
        for output, expected in (("count", Number), ("key", Text)):
            value = namespace["Mixed"](output)
            self.assertIsInstance(deserialize_signal(value.id, [value.to_json()]), expected)

    def test_whole_floats_and_integers_share_signal_ids(self):
        self.assertEqual(Constant(20).id, Constant(20.0).id)
        integers = LinearCombination([1, -2], [20, 0.5])
        floats = LinearCombination([1.0, -2.0], [20.0, 0.5])
        self.assertEqual(integers.id, floats.id)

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

    def test_choice_and_selector_types_list_the_allowed_values(self):
        for cls, field, allowed in (
            (BollingerBand, "output", Literal["middle", "upper", "lower", "percent_b"]),
        ):
            self.assertEqual(get_type_hints(cls.__init__)[field], allowed)

    def test_labels_omit_defaults_and_keep_selected_output(self):
        band = BollingerBand(Midpoint("OKX.MONUSDT"), TimeClock(1), Constant(10), Constant(2), "lower")
        self.assertEqual(
            band.readable_str(),
            "BollingerBand(input=Midpoint, clock=TimeClock, length=10, num_std=2, output=lower)",
        )
