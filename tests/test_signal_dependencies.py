from copy import copy, deepcopy
from dataclasses import dataclass, replace
import pickle
import unittest
from unittest.mock import patch

from monte._hashing import canonical_json_digest
from monte.signals import (
    Accumulator,
    Aggregate,
    BollingerBand,
    BookField,
    Cond,
    Constant,
    EMA,
    Expression,
    Hold,
    ImpliedApy,
    LinearCombination,
    Midpoint,
    PreviousPacket,
    Signal,
    TimeClock,
    TreeEnsemble,
    VolumeClockedEMA,
    WeightedEMA,
    deserialize_signal,
)


def _diamond_chain(signal_type: type[Signal] = Signal) -> list[Signal]:
    signals = [signal_type("Price", {"instrument": "KURU2.MONUSDC"})]
    for level in range(12):
        left = signal_type(f"Left{level}", {"input": signals[-1]})
        right = signal_type(f"Right{level}", {"input": signals[-1]})
        join = signal_type(f"Join{level}", {"inputs": [left, right]})
        signals.extend((left, right, join))
    return signals


class SignalDependencyTests(unittest.TestCase):
    def test_long_operator_chain(self) -> None:
        price = Midpoint("KURU2.MONUSDC")

        def chain() -> Signal:
            return sum([price] * 2000)

        with self.subTest(walk="id"):
            root_id = chain().id
            self.assertTrue(root_id.startswith("Expression:"))
        with self.subTest(walk="closure"):
            specs = [signal.to_json() for signal in chain().closure()]
            self.assertEqual(len(specs), 2002)
            self.assertEqual(specs[-1]["signals"], [specs[-2]["id"], price.id])
        with self.subTest(walk="required_instruments"):
            self.assertEqual(chain().required_instruments, {"KURU2.MONUSDC"})

    def test_signal_cycle_names_the_inputs_on_the_path(self) -> None:
        expression = Expression("s0", [Constant(1)])
        previous = PreviousPacket(expression)
        expression.signals[0] = previous
        root = Signal("Root", {"input": expression})
        for walk in (lambda: root.id, root.closure, lambda: root.required_instruments):
            with self.subTest(walk=walk):
                with self.assertRaisesRegex(
                    ValueError, "Expression -> PreviousPacket -> Expression"
                ):
                    walk()

    def test_extension_dependency_cycle(self) -> None:
        class Loop(Signal):
            def dependencies(self) -> list[Signal]:
                return [self]

        with self.assertRaisesRegex(ValueError, "Loop -> Loop"):
            Loop("Loop").closure()

    def test_invalid_extension_dependency_does_not_end_the_walk(self) -> None:
        class BrokenSignal(Signal):
            def dependencies(self):
                return [None, Midpoint("KURU2.MONUSDC")]

        with self.assertRaises(AttributeError):
            BrokenSignal("Broken").closure()

    def test_instruments_follow_changed_inputs_before_serialization(self) -> None:
        expression = Expression("s0", [Midpoint("KURU2.MONUSDC")])
        root = PreviousPacket(expression)
        self.assertEqual(root.required_instruments, {"KURU2.MONUSDC"})
        replacement = Midpoint("BINANCE.BTCUSDTP")
        expression.signals[0] = replacement
        self.assertEqual(expression.to_json()["signals"], [replacement.id])
        self.assertEqual(root.required_instruments, {"BINANCE.BTCUSDTP"})

    def test_extension_field_cannot_supply_the_cached_id(self) -> None:
        @dataclass(frozen=True)
        class CustomSignal(Signal):
            _signal_id: str = "extension field"

        child = CustomSignal("Price", {"instrument": "KURU2.MONUSDC"})
        expected = Signal(child.name, child.params)
        self.assertEqual(PreviousPacket(child).id, PreviousPacket(expected).id)
        self.assertEqual(child.id, expected.id)
        self.assertEqual(child._signal_id, "extension field")

    def test_shared_signals_are_digested_once(self) -> None:
        calls = 0

        def count_digest(value, length):
            nonlocal calls
            calls += 1
            return canonical_json_digest(value, length)

        with patch("monte.signals.signal.canonical_json_digest", count_digest):
            signals = _diamond_chain()
            root = signals[-1]
            root.dependencies()
            self.assertEqual(root.to_json()["id"], root.id)
            self.assertEqual(calls, len(signals))

    def test_dependencies_read_a_shared_extension_id_once(self) -> None:
        visits = []

        class CustomSignal(Signal):
            @property
            def id(self) -> str:
                visits.append(self)
                return "custom:" + super().id

        child = CustomSignal("Price")
        root = Signal("Parent", {"input": child, "nested": [{"other": child}]})
        self.assertEqual(root.dependencies(), [child])
        self.assertEqual(visits, [child])

    def test_closure_visits_each_shared_signal_once(self) -> None:
        visits = []

        class ObservedSignal(Signal):
            @property
            def id(self) -> str:
                return self.name

            def dependencies(self) -> list[Signal]:
                visits.append(self)
                return super().dependencies()

        signals = _diamond_chain(ObservedSignal)
        self.assertEqual(signals[-1].closure(), signals)
        self.assertCountEqual([s.name for s in visits], [s.name for s in signals])

    def test_required_instruments_visits_each_shared_signal_once(self) -> None:
        visits = []

        class ObservedSignal(Signal):
            def _compute_instruments(self, memo: dict[int, set[str]]) -> set[str]:
                visits.append(self)
                return super()._compute_instruments(memo)

        signals = _diamond_chain(ObservedSignal)
        result = signals[-1].required_instruments
        self.assertEqual(result, {"KURU2.MONUSDC"})
        self.assertCountEqual([s.name for s in visits], [s.name for s in signals])
        result.clear()
        self.assertEqual(signals[-1].required_instruments, {"KURU2.MONUSDC"})

    def test_components_share_one_instrument_walk(self) -> None:
        visits = []

        class CustomPrice(Signal):
            @property
            def required_instruments(self) -> set[str]:
                visits.append(self)
                return {"KURU2.MONUSDC"}

        price = CustomPrice("Price")
        average = EMA(price, TimeClock(1), Constant(10))
        combined = LinearCombination([1, 2], [average, price])
        root = Expression("s0-s1", [PreviousPacket(combined), average])
        self.assertEqual(root.required_instruments, {"KURU2.MONUSDC"})
        self.assertEqual(visits, [price])

    def test_instrument_override_can_change_the_base_set(self) -> None:
        class CustomPrice(Signal):
            @property
            def required_instruments(self) -> set[str]:
                result = super().required_instruments
                result.remove("KURU2.MONUSDC")
                result.add("BINANCE.BTCUSDTP")
                return result

        price = CustomPrice("Price", {"input": Midpoint("KURU2.MONUSDC")})
        root = PreviousPacket(price)
        self.assertEqual(root.required_instruments, {"BINANCE.BTCUSDTP"})
        self.assertEqual(price.required_instruments, {"BINANCE.BTCUSDTP"})
        root.required_instruments.clear()
        self.assertEqual(root.required_instruments, {"BINANCE.BTCUSDTP"})

    def test_shared_and_equal_signals_keep_ids_and_first_dependency_order(self) -> None:
        price = Midpoint("KURU2.MONUSDC")
        weight = Constant(2)
        left = Expression("s0*s1", [price, weight])
        right = Expression("s0+s1", [price, Constant(2)])
        root = Expression("s0-s1+s2+s3", [left, right, price, Midpoint("KURU2.MONUSDC")])
        dependencies = root.dependencies()
        self.assertEqual(dependencies, [left, right, price])
        self.assertIs(dependencies[2], price)
        closure = root.closure()
        self.assertIs(closure[0], price)
        self.assertIs(closure[1], weight)
        self.assertEqual(
            [signal.id for signal in closure],
            [
                "Midpoint:35b86228c032ee0b",
                "Constant:49c987621f206f09",
                "Expression:982630e255a6cc41",
                "Expression:9e820a269592cb18",
                "Expression:1fc6346246b72ab1",
            ],
        )
        self.assertEqual(root.to_json()["signals"], [left.id, right.id, price.id, price.id])

    def test_equal_ids_do_not_hide_distinct_extension_dependencies(self) -> None:
        class CustomSignal(Signal):
            @property
            def id(self) -> str:
                return "custom"

            def dependencies(self) -> list[Signal]:
                return [self.params["source"]]

        first = CustomSignal("First", {"source": Constant(1)})
        second = CustomSignal("Second", {"source": Constant(2)})
        left = PreviousPacket(first)
        right = Hold(second, TimeClock(1))
        root = Expression("s0+s1", [left, right])
        self.assertEqual(
            root.closure(),
            [Constant(1), first, left, Constant(2), TimeClock(1), right, root],
        )

    def test_cached_id_is_not_part_of_signal_fields(self) -> None:
        signal = Signal("Price", {"instrument": "KURU2.MONUSDC"})
        original_id = signal.id
        fresh = Signal("Price", signal.params)
        self.assertEqual(signal, fresh)
        self.assertEqual(repr(signal), repr(fresh))
        for clone in (copy(signal), deepcopy(signal), pickle.loads(pickle.dumps(signal))):
            self.assertEqual(clone, signal)
            self.assertEqual(clone.id, original_id)
        changed = replace(signal, params={"instrument": "BINANCE.BTCUSDTP"})
        self.assertEqual(changed.id, Signal("Price", changed.params).id)
        self.assertNotEqual(changed.id, original_id)

    def test_exclude_own_orders_is_a_different_signal_only_when_set(self) -> None:
        name = "BINANCE.BTCUSDTP"
        for plain, excluding in (
            (Midpoint(name), Midpoint(name, exclude_own_orders=True)),
            (
                BookField(name, "bid", "price"),
                BookField(name, "bid", "price", exclude_own_orders=True),
            ),
        ):
            with self.subTest(signal=plain.name):
                # Left out when unset, so existing signal IDs stay the same.
                self.assertNotIn("exclude_own_orders", plain.params)
                self.assertIs(excluding.params["exclude_own_orders"], True)
                self.assertNotEqual(plain.id, excluding.id)
                self.assertEqual(
                    deserialize_signal(excluding.id, [excluding.to_json()]), excluding
                )

        with self.assertRaisesRegex(ValueError, "'price' and 'quantity' only"):
            BookField(name, "bid", "near_price", exclude_own_orders=True)

    def test_dependencies_require_signal_instances(self) -> None:
        price = Midpoint("KURU2.MONUSDC")
        clock = TimeClock(1)
        length = Constant(10)
        weight = Constant(2)
        signals = [
            Accumulator(price, clock, clock),
            Aggregate(price, "sum", clock),
            Hold(price, clock),
            PreviousPacket(price),
            Cond(clock, price, weight),
            EMA(price, clock, length),
            WeightedEMA(price, weight, clock, length),
            BollingerBand(price, clock, length, weight, "upper"),
            VolumeClockedEMA(price, weight, length),
            ImpliedApy(price, expiry_s=1_900_000_000),
            Expression("s0 + s1", [price, weight]),
            LinearCombination([1, 2], [price, weight]),
            TreeEnsemble([price, weight], trees=[], clock=clock),
        ]
        for signal in signals:
            with self.subTest(signal=signal.name):
                specs = [s.to_json() for s in signal.closure()]
                self.assertEqual(deserialize_signal(signal.id, specs), signal)

            for field, value in signal.params.items():
                if isinstance(value, Signal):
                    invalid = value.to_json()
                    message = rf"{field} must be a Signal"
                elif field == "signals":
                    invalid = [price, weight.to_json()]
                    message = r"signals\[1\] must be a Signal"
                else:
                    continue
                with self.subTest(signal=signal.name, field=field):
                    with self.assertRaisesRegex(TypeError, message):
                        type(signal)(**{**signal.params, field: invalid})

    def test_rejects_mappings_in_place_of_signal_sequences(self) -> None:
        for signals in ({}, {"price": Constant(1)}):
            with self.subTest(signals=signals):
                with self.assertRaisesRegex(TypeError, "signals must be a sequence"):
                    Expression("s0", signals)
                with self.assertRaisesRegex(TypeError, "signals must be a sequence"):
                    LinearCombination([1] * len(signals), signals)

    def test_only_optional_dependencies_accept_none(self) -> None:
        price = Midpoint("KURU2.MONUSDC")
        clock = TimeClock(1)
        self.assertIsNone(Accumulator(price, clock, None).reset_signal)
        self.assertIsNone(Aggregate(price, "sum", None).sample_signal)
        with self.assertRaisesRegex(TypeError, "clock must be a Signal"):
            EMA(price, None, Constant(10))
