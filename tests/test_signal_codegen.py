import json
from pathlib import Path
import subprocess
import sys
from typing import Literal, get_type_hints
import unittest

from monte.signals import (
    BollingerBand,
    BookDiff,
    Constant,
    Midpoint,
    LinearCombination,
    Number,
    TreeEnsemble,
    Signal,
    PassiveOFI,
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
                "name": "BookDiff",
                "args": ["instrument"],
                "params": [{"name": "instrument", "type": "instrument"}],
                "outputs": {"type": "BookDiff"},
            },
            {
                "name": "CountRemovals",
                "args": ["diff"],
                "inputs": [{"name": "diff", "type": "BookDiff", "kind": "one"}],
                "outputs": {"type": "number"},
            },
            {
                "name": "OrderChanges",
                "doc": "Book changes for two instruments.",
                "args": ["left", "right"],
                "params": [{"name": "left", "type": "instrument"}, {"name": "right", "type": "instrument"}],
                "outputs": {"type": "Changes"},
            },
            {
                "name": "CountChanges",
                "args": ["changes", "scale", "weights"],
                "inputs": [{"name": "changes", "type": "Changes", "kind": "one"}],
                "params": [
                    {"name": "scale", "type": "float", "to_float": True, "gt": 0},
                    {"name": "weights", "type": "floats"},
                ],
                "outputs": {"type": "number"},
            },
        ]
        source = subprocess.check_output(
            [sys.executable, "-m", "monte.signals._codegen", "--module", "changes"],
            input=json.dumps({"signals": signals, "custom_types": ["BookDiff", "Changes"]}), text=True,
        )
        for name in ("CountRemovals", "OrderChanges", "CountChanges"):
            self.addCleanup(unregister_signal_type, name)
        namespace = {"__name__": __name__}
        exec(source, namespace)
        self.assertIs(namespace["BookDiff"], BookDiff)
        diff = BookDiff("KURU1.MONUSDC")
        self.assertEqual(namespace["CountRemovals"](diff).to_json()["diff"], diff.id)
        changes = namespace["OrderChanges"]("KURU.MONUSDC", "EX.B")
        self.assertEqual(changes.left, "KURU1.MONUSDC")
        self.assertEqual(changes.required_instruments, {"KURU1.MONUSDC", "EX.B"})
        self.assertNotIsInstance(changes, Number)
        counted = namespace["CountChanges"](changes, 2, (1, 2.5))
        self.assertIsInstance(counted, Number)
        self.assertIsInstance(counted.scale, float)
        self.assertEqual(counted.weights, [1, 2.5])
        specs = [signal.to_json() for signal in counted.closure()]
        self.assertEqual(deserialize_signal(counted.id, specs), counted)
        self.assertIs(registered_signal_types()["BookDiff"], BookDiff)
        with self.assertRaises(TypeError):
            namespace["CountRemovals"](changes)
        with self.assertRaises(TypeError):
            namespace["CountChanges"](Constant(1), 1, [])
        with self.assertRaises(ValueError):
            namespace["CountChanges"](changes, 0, [])
        with self.assertRaises(ValueError):
            namespace["CountChanges"](changes, 1, [False])

    def test_impossible_explicit_order_writes_nothing(self):
        schema = {"custom_types": [], "signals": [{
            "name": "InvalidOrder", "args": ["scale", "output"],
            "params": [{"name": "scale", "type": "float", "default": 1.0}],
            "outputs": {"key": "output", "choices": [
                {"name": "up", "type": "number"}, {"name": "down", "type": "number"},
            ]},
        }]}
        failed = subprocess.run([sys.executable, "-m", "monte.signals._codegen"],
                                input=json.dumps(schema), text=True, capture_output=True)
        self.assertNotEqual(failed.returncode, 0)
        self.assertIn("InvalidOrder: required argument 'output'", failed.stderr)
        self.assertEqual(failed.stdout, "")

    def test_mixed_outputs_explain_the_generator_limit(self):
        with self.assertRaisesRegex(ValueError, "Mixed: mixed output types"):
            generate({"custom_types": ["Changes"], "signals": [{
                "name": "Mixed", "args": ["output"], "outputs": {"key": "output", "choices": [
                    {"name": "count", "type": "number"}, {"name": "diff", "type": "Changes"},
                ]},
            }]})

    def test_scalar_extension_needs_number(self):
        class OldWrapper(Signal):
            pass
        with self.assertRaisesRegex(TypeError, "inherit from Number"):
            Constant(1) + OldWrapper("OldWrapper")

    def test_model_iterables_preserve_ids_without_accepting_mappings(self):
        inputs = [Constant(1)]
        tree = {"split_indices": [0], "split_conditions": [2.0], "left_children": [-1],
                "right_children": [-1], "default_left": [False]}
        self.assertEqual(LinearCombination(iter([2]), inputs).id, LinearCombination([2], inputs).id)
        self.assertEqual(TreeEnsemble(inputs, iter([tree])).id, TreeEnsemble(inputs, [tree]).id)
        for invalid in ("", {}):
            with self.assertRaises(ValueError):
                LinearCombination(invalid, [])
            with self.assertRaises(ValueError):
                TreeEnsemble([], invalid)

    def test_choice_and_selector_types_list_the_allowed_values(self):
        for cls, field, allowed in (
            (BookDiff, "unit", Literal["notional", "base", "normalized"]),
            (BollingerBand, "output", Literal["middle", "upper", "lower", "percent_b"]),
        ):
            self.assertEqual(get_type_hints(cls.__init__)[field], allowed)
            self.assertEqual(get_type_hints(getattr(cls, field).fget)["return"], allowed)

    def test_selector_keeps_inputs_and_omitted_defaults(self):
        diff = BookDiff("OKX.MONUSDT", 15.0, levels=2)
        ofi = PassiveOFI(diff, 0.5)
        self.assertEqual(ofi.queue_add.params, {"diff": diff, "power": 0.5, "output": "queue_add"})
        self.assertEqual(ofi.queue_add.net.id, ofi.id)
        self.assertEqual(ofi.output, "net")
        self.assertIsNone(diff.decay_bps)
        self.assertNotIn("decay_bps", diff.params)
        with self.assertRaises(AttributeError):
            ofi.output = "add"
        with self.assertRaises(TypeError):
            PassiveOFI(Midpoint("OKX.MONUSDT"))

    def test_labels_omit_defaults_and_keep_selected_output(self):
        diff = BookDiff("OKX.MONUSDT")
        self.assertEqual(diff.readable_str(), "BookDiff(instrument=OKX.MONUSDT)")
        self.assertEqual(PassiveOFI(diff).readable_str(), "PassiveOFI(diff=BookDiff)")
        band = BollingerBand(Midpoint(diff.instrument), TimeClock(1), Constant(10), Constant(2), "upper")
        self.assertEqual(
            band.lower.readable_str(),
            "BollingerBand(input=Midpoint, clock=TimeClock(1s), length=10, num_std=2, output=lower)",
        )
        self.assertEqual(band.lower.upper.id, band.id)
