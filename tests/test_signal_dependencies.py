import unittest
from unittest.mock import patch

from monte._hashing import canonical_json_digest
from monte.signals import (
    Accumulator,
    Aggregate,
    BollingerBand,
    BookDiff,
    BookField,
    Cond,
    Constant,
    EMA,
    Expression,
    Hold,
    ImpliedApy,
    LinearCombination,
    Midpoint,
    Number,
    PassiveOFI,
    PreviousPacket,
    Signal,
    TimeClock,
    TimeLag,
    TreeEnsemble,
    VolumeClockedEMA,
    WeightedEMA,
    deserialize_signal,
)


class SignalDependencyTests(unittest.TestCase):
    def test_custom_values_do_not_become_numbers(self) -> None:
        price = Midpoint("KURU2.MONUSDC")
        diff = BookDiff(price.instrument)
        self.assertIsInstance(PassiveOFI(diff) + price, Number)
        for invalid in (
            lambda: -diff,
            lambda: 2 ** diff,
            lambda: diff * 2,
            lambda: price < diff,
            lambda: Signal("Raw") + price,
            lambda: price + Signal("Raw"),
            lambda: Accumulator(price, price, diff),
            lambda: EMA(diff, price, price),
            lambda: Expression("s0", [diff]),
            lambda: Hold(diff, price),
            lambda: PreviousPacket(diff),
            lambda: LinearCombination([1], [diff]),
            lambda: TimeLag(diff, 1),
            lambda: PassiveOFI(price),
        ):
            with self.subTest(line=invalid.__code__.co_firstlineno):
                self.assertRaises(TypeError, invalid)

    def test_long_chain_does_not_recurse(self) -> None:
        price = Midpoint("KURU2.MONUSDC")
        chain = sum([price] * 2000)
        self.assertEqual(chain.required_instruments, {"KURU2.MONUSDC"})
        self.assertEqual(len(chain.closure()), 2002)

    def test_shared_inputs_keep_ids_and_order_and_are_hashed_once(self) -> None:
        price = Midpoint("KURU2.MONUSDC")
        left = Expression("s0*s1", [price, Constant(2)])
        right = Expression("s0+s1", [price, Constant(2)])
        root = Expression("s0-s1+s2", [left, right, price])
        with patch(
            "monte.signals.signal.canonical_json_digest", wraps=canonical_json_digest
        ) as digest:
            closure = [signal.id for signal in root.closure()]
        self.assertEqual(
            closure,
            [
                "Midpoint:35b86228c032ee0b",
                "Constant:49c987621f206f09",
                "Expression:982630e255a6cc41",
                "Expression:9e820a269592cb18",
                root.id,
            ],
        )
        self.assertEqual(digest.call_count, 6)

    def test_expression_without_inputs_needs_no_instruments(self) -> None:
        self.assertEqual(Expression("1 + 2", []).required_instruments, set())

    def test_cycle_raises(self) -> None:
        expression = Expression("s0", [Constant(1)])
        expression.signals[0] = PreviousPacket(expression)
        with self.assertRaisesRegex(ValueError, "Expression -> PreviousPacket -> Expression"):
            expression.id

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
