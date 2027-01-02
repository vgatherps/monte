import copy
import pickle
import unittest
from unittest.mock import patch

from monte._hashing import canonical_json_digest
from monte.strategy import Aggressor
from monte.signals import (
    Accumulator,
    AggressorTrade,
    Aggregate,
    RunningStats,
    BollingerBands,
    RollingRank,
    BookField,
    Cond,
    Constant,
    EMA,
    EWCovariance,
    Expression,
    Hold,
    ImpliedApy,
    RealizedApy,
    LinearCombination,
    Midpoint,
    Number,
    Now,
    PreviousPacket,
    PriceForNotional,
    PriceForRestingQuantity,
    PriceForSize,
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
        diff = Signal("Changes")
        self.assertIsInstance(Number("Raw") + price, Number)
        self.assertIs(price.__add__(object()), NotImplemented)
        for invalid in (
            lambda: diff * 2,
            lambda: price < diff,
            lambda: Accumulator(price, price, diff),
            lambda: EMA(diff, price, price),
            lambda: Expression("s0", [diff]),
            lambda: PreviousPacket(diff),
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
        self.assertEqual(closure, [price.id, left.signals[1].id, left.id, right.id, root.id])
        self.assertEqual(digest.call_count, 6)

    def test_signal_keys_distinguish_types_values_and_selected_outputs(self) -> None:
        raw = [Signal("Raw", {"value": value}) for value in (1, 1.0, True)]
        self.assertNotEqual(raw[0], raw[1])
        self.assertNotEqual(raw[0], raw[2])
        self.assertNotEqual(raw[0], Number("Raw", {"value": 1}))
        bands = BollingerBands(1, 1, 10, 2)
        keys = {*raw, bands.upper, bands.lower}
        self.assertEqual(len(keys), 5)
        self.assertIn(BollingerBands(1, 1, 10, 2).upper, keys)

    def test_equal_graphs_can_be_used_as_dictionary_keys(self) -> None:
        price = Midpoint("EX.A")
        labels = {price + price: "twice"}
        self.assertEqual(labels[Midpoint("EX.A") + Midpoint("EX.A")], "twice")

    def test_defaults_only_omit_values_of_the_same_type(self) -> None:
        class Custom(Signal):
            _defaults = {"level": 0, "enabled": True, "scale": 1}

        values = {"level": False, "enabled": 1, "scale": 1.0}
        self.assertEqual(Custom("Custom", values).params, values)
        self.assertEqual(Custom("Custom", Custom._defaults).params, {})

    def test_numbers_are_constants_in_required_optional_and_list_inputs(self) -> None:
        signal = Accumulator(PreviousPacket(2), 1.0, 3)
        self.assertEqual(signal, Accumulator(PreviousPacket(Constant(2)), Constant(1.0), Constant(3)))
        self.assertEqual(Expression("s0+s1", [signal, 1]), signal + 1)
        for invalid in (True, float("nan"), float("inf")):
            with self.subTest(value=invalid), self.assertRaises((TypeError, ValueError)):
                EMA(signal, 1, invalid)

    def test_pickle_preserves_generic_signals(self) -> None:
        signal = Hold(PreviousPacket(1), 2)
        self.assertEqual(pickle.loads(pickle.dumps(signal)), signal)

    def test_selected_output_uses_its_producers_instruments(self) -> None:
        from monte.signals.signal import Output, _Node

        class Quotes(_Node):
            _inputs = ()
            bid = Output(Number)
            ask = Output(Number)

            @property
            def required_instruments(self) -> set[str]:
                return {f"{self.params['venue']}.{self.params['symbol']}"}

        quotes = Quotes("Quotes", {"venue": "EX", "symbol": "A"})
        self.assertEqual(quotes.bid.required_instruments, {"EX.A"})
        self.assertEqual((quotes.ask - quotes.bid).required_instruments, {"EX.A"})

    def test_expression_without_inputs_needs_no_instruments(self) -> None:
        self.assertEqual(Expression("1 + 2", []).required_instruments, set())

    def test_params_are_immutable_and_detached_from_the_caller(self) -> None:
        values = [{"weights": [1, 2]}]
        signal = Signal("Custom", {"values": values})
        original = signal.to_json()
        values[0]["weights"][0] = 3
        with self.assertRaises(TypeError):
            signal.params["values"] = ()
        with self.assertRaises(TypeError):
            signal.params["values"][0]["weights"] = ()
        with self.assertRaises(TypeError):
            signal.params["values"][0]["weights"][0] = 3
        for clone in (signal, copy.deepcopy(signal), pickle.loads(pickle.dumps(signal))):
            self.assertEqual(clone.to_json(), original)

    def test_signal_has_no_truth_value(self) -> None:
        with self.assertRaisesRegex(TypeError, "use Cond"):
            if Constant(1):
                self.fail("signal chose a branch while building the graph")

    def test_text_is_not_numeric(self) -> None:
        key = AggressorTrade("EX.A").aggressor_key
        with self.assertRaises(TypeError):
            key + 1
        with self.assertRaisesRegex(TypeError, "input.*Number.*Text"):
            EMA(key, TimeClock(1), Constant(2))

    def test_valuation_must_be_numeric(self) -> None:
        with self.assertRaisesRegex(TypeError, "valuation.*Changes"):
            Aggressor(Signal("Changes"), "EX.A", 1, 1, 1, 0, 0)
        with self.assertRaisesRegex(TypeError, r"valuation.*Constant\(100\)"):
            Aggressor(100, "EX.A", 1, 1, 1, 0, 0)

    def test_exclude_own_orders_is_a_different_signal_only_when_set(self) -> None:
        name = "BINANCE.BTCUSDTP"
        for plain, excluding in (
            (Midpoint(name), Midpoint(name, exclude_own_orders=True)),
            (
                BookField(name, "bid", "price"),
                BookField(name, "bid", "price", exclude_own_orders=True),
            ),
            (PriceForSize(name, 1), PriceForSize(name, 1, exclude_own_orders=True)),
            (PriceForNotional(name, 1000), PriceForNotional(name, 1000, exclude_own_orders=True)),
            (
                PriceForRestingQuantity(name, 25),
                PriceForRestingQuantity(name, 25, exclude_own_orders=True),
            ),
        ):
            with self.subTest(signal=plain.name):
                # Left out when unset, so existing signal IDs stay the same.
                self.assertNotIn("exclude_own_orders", plain.params)
                self.assertIs(excluding.params["exclude_own_orders"], True)
                self.assertNotEqual(plain.id, excluding.id)
                self.assertEqual(
                    deserialize_signal(excluding.id, [s.to_json() for s in excluding.closure()]), excluding
                )

        with self.assertRaisesRegex(ValueError, "'price' and 'quantity' only"):
            BookField(name, "bid", "near_price", exclude_own_orders=True)

    def test_inputs_reject_serialized_signals(self) -> None:
        price = Midpoint("KURU2.MONUSDC")
        clock = TimeClock(1)
        length = Constant(10)
        weight = Constant(2)
        signals = [
            Accumulator(price, clock, clock),
            RunningStats(price, clock).sum,
            Hold(price, clock),
            TimeLag(price, 1),
            BollingerBands(price, clock, length, weight).upper,
            PreviousPacket(price),
            Cond(clock, price, weight),
            EMA(price, clock, length),
            EWCovariance(price, weight, clock),
            WeightedEMA(price, weight, clock, length),
            BollingerBands(price, clock, length, weight, min_std=weight).percent_b,
            RollingRank(price, clock, 20),
            VolumeClockedEMA(price, weight, length),
            ImpliedApy(price, expiry_s=1_900_000_000),
            RealizedApy(price, window_s=604_800, min_window_s=3_600),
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
                    expected = {"moments": "CovarianceMoments", "window": "WindowSamples"}.get(field, "Number")
                    message = rf"{field} must be a {expected}"
                elif field == "signals":
                    invalid = [price, weight.to_json()]
                    message = r"signals\[1\] must be a Number"
                else:
                    continue
                with self.subTest(signal=signal.name, field=field):
                    with self.assertRaisesRegex(TypeError, message):
                        type(signal._node)(**{**signal.params, field: invalid})

    def test_deserialize_tuple_of_signal_ids(self) -> None:
        left, right = Constant(2), Constant(3)
        total = Expression("s0 + s1", [left, right])
        spec = dict(total.to_json(), signals=(left.id, right.id))
        self.assertEqual(deserialize_signal(total.id, [spec, left.to_json(), right.to_json()]), total)

    def test_an_old_copy_of_an_integer_does_not_load_as_a_rounded_number(self) -> None:
        now, one = Now(), Constant(1)
        inputs = [now.to_json(), one.to_json()]
        for name, params in (
            ("Hold", {"input_signal": now.id, "update_signal": one.id}),
            ("PreviousPacket", {"input_signal": now.id}),
            ("Cond", {"condition": one.id, "signal_if_true": now.id, "signal_if_false": now.id}),
        ):
            node_id = f"{name}:{canonical_json_digest(params, 16)}"
            with self.subTest(signal=name), self.assertRaisesRegex(ValueError, f"need {name}Integer"):
                deserialize_signal(node_id, [*inputs, {"id": node_id, "type": name, **params}])

    def test_rejects_mappings_in_place_of_signal_sequences(self) -> None:
        for signals in ({}, {"price": Constant(1)}):
            with self.subTest(signals=signals):
                with self.assertRaisesRegex(TypeError, "signals must be a sequence"):
                    Expression("s0", signals)
                with self.assertRaisesRegex(TypeError, "signals must be a sequence"):
                    LinearCombination([1] * len(signals), signals)

    def test_aggregate_selects_a_running_stat_and_keeps_the_window(self) -> None:
        price, clock = Midpoint("KURU2.MONUSDC"), TimeClock(1)
        self.assertEqual(Aggregate(price, "mean", clock, 42), RunningStats(price, clock, 42).mean)
        with self.assertRaisesRegex(ValueError, "mode"):
            Aggregate(price, "median")
        with self.assertRaisesRegex(ValueError, "start_ns"):
            RunningStats(price, start_ns=-1)

    def test_only_optional_dependencies_accept_none(self) -> None:
        price = Midpoint("KURU2.MONUSDC")
        clock = TimeClock(1)
        self.assertIsNone(Accumulator(price, clock, None).reset_signal)
        self.assertIsNone(RunningStats(price, None).sample_signal)
        with self.assertRaisesRegex(TypeError, "clock must be a Number"):
            EMA(price, None, Constant(10))
