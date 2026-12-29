from __future__ import annotations

import json
import os
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from monte.fitting import (
    load_signal,
    save_signal,
    signal_from_dict,
    signal_to_dict,
)
from monte.signals import (
    Accumulator,
    AggressorTrade,
    BlockchainAttr,
    BollingerBands,
    BookActivityImpulse,
    BookField,
    Cond,
    Constant,
    EMA,
    Expression,
    ExternalScalar,
    Hold,
    Invalid,
    LinearCombination,
    MarketDataCounts,
    Midpoint,
    PassiveOFIImpulse,
    PreviousPacket,
    RunningStats,
    PriceForNotional,
    PriceForRestingQuantity,
    PriceForSize,
    TimeClock,
    Trade,
    TradeImpactImpulse,
    TradePacket,
    VolumeClockedEMA,
    WeightedEMA,
    deserialize_signal,
    deserialize_signal_closure,
)
from monte.signal_sampling import BookSampler, ClockSampler, SignalSampling, SignalSamplingSpec, TradeSampler
from monte.strategy import Quoter, Strategy


class SignalSerializationTests(unittest.TestCase):
    def test_save_and_load_signal_closure(self) -> None:
        valuation = LinearCombination(
            weights=[0.8, 0.2],
            signals=[
                Midpoint("COINBASE.MONUSD"),
                PriceForSize("OKX.MONUSDT", target_qty=1000),
            ],
        )

        with TemporaryDirectory() as tmp:
            path = Path(tmp) / "valuation.json"
            saved = save_signal(path, valuation, metadata={"fit": "demo"})
            loaded = load_signal(path)
            payload = json.loads(path.read_text())

        self.assertEqual(saved, valuation)
        self.assertEqual(loaded, valuation)
        self.assertEqual(payload["valuation_id"], valuation.id)
        self.assertEqual(payload["metadata"], {"fit": "demo"})
        self.assertNotIn("pnl_valuation_id", payload)
        self.assertEqual(
            {signal["id"] for signal in payload["signals"]},
            {signal.id for signal in valuation.closure()},
        )

    def test_deserialized_valuation_can_build_strategy(self) -> None:
        valuation = LinearCombination(
            weights=[0.8, 0.2],
            signals=[
                Midpoint("COINBASE.MONUSD"),
                PriceForSize("OKX.MONUSDT", target_qty=1000),
            ],
        )
        loaded = signal_from_dict(signal_to_dict(valuation))
        quoter = Quoter(
            valuation=loaded,
            instrument="KURU1.MONUSDC",
            quantity=1000,
            iterations_widen=3,
            iterations_max=3,
            baseline_edge_bps=0.5,
            prop_skew_entry=0,
            prop_skew_exit=0,
            prop_maintain=0,
        )

        payload = Strategy(
            actors=[quoter],
            pnl_mark_signal=Midpoint("KURU1.MONUSDC"),
            pnl_monitor_params={"drawdown_reduce": 500, "drawdown_shutdown": 1000},
        ).to_dict()

        self.assertEqual(payload["actors"][0]["valuation"], valuation.id)
        self.assertEqual(
            {signal["id"] for signal in payload["signals"]},
            {signal.id for signal in loaded.closure()} | {Midpoint("KURU1.MONUSDC").id},
        )

    def test_deserializes_supported_signal_types(self) -> None:
        midpoint = Midpoint("COINBASE.MONUSD")
        trade_price = Trade("BINANCE.MONUSDTP").price
        trade_qty = Trade("BINANCE.MONUSDTP").quantity
        trade_clock = Expression("s0 != 0", [trade_qty])
        time_clock = TimeClock(1)
        length = Constant(5)
        weighted = WeightedEMA(
            input=trade_price,
            weight=trade_qty,
            clock=trade_clock,
            length=length,
        )
        volume_ema = VolumeClockedEMA(
            input=trade_price,
            weight=trade_qty,
            half_life=Constant(100),
        )
        ema = EMA(input=midpoint, clock=time_clock, length=length)
        condition = Expression("s0 > s1", [weighted, Constant(0)])

        signals = [
            midpoint,
            BookField("COINBASE.MONUSD", "bid", "price", 0),
            PriceForSize("COINBASE.MONUSD", target_qty=1000),
            PriceForNotional(
                "COINBASE.MONUSD",
                target_notional=1000,
                invalid_if_out_of_size=False,
            ),
            PriceForRestingQuantity("COINBASE.MONUSD", max_depth_bps=25, levels=2),
            trade_price,
            TradePacket("BINANCE.MONUSDTP").quantity,
            BlockchainAttr("KURU1.MONUSDC", "BlockNumber"),
            ExternalScalar("EXT_SYNTH.MONUSDC", "fair_value"),
            MarketDataCounts("KURU1.MONUSDC").packets,
            Invalid(),
            time_clock,
            PreviousPacket(trade_price),
            Hold(input_signal=midpoint, update_signal=trade_clock),
            Accumulator(
                input_signal=trade_qty,
                snap_signal=trade_clock,
                reset_signal=Expression("s0 > s1", [trade_qty, Constant(10)]),
            ),
            Cond(condition=condition, signal_if_true=weighted, signal_if_false=ema),
            ema,
            weighted,
            volume_ema,
            Expression("s0+s1", [midpoint, weighted]),
            LinearCombination(weights=[0.25, 0.75], signals=[midpoint, weighted]),
        ]

        for signal in signals:
            with self.subTest(signal=signal.name):
                payload = signal_to_dict(signal)
                self.assertEqual(signal_from_dict(payload), signal)
                self.assertEqual(
                    deserialize_signal(signal.id, payload["signals"]),
                    signal,
                )

    def test_old_selector_calls_pick_named_outputs(self) -> None:
        from monte.signals import (
            AggressorTradeImpulse, BollingerBand, TradeAttrImpulse, TradePacketAccumulatorImpulse,
        )

        inst = "COINBASE.MONUSD"
        for select, node in ((TradeAttrImpulse, Trade(inst)), (TradePacketAccumulatorImpulse, TradePacket(inst)),
                             (AggressorTradeImpulse, AggressorTrade(inst))):
            for field in node._outputs:
                self.assertEqual(select(inst, field), getattr(node, field))
            with self.assertRaises(ValueError):
                select(inst, "unknown")
        args = (Trade(inst).price, TimeClock(1), Constant(20), Constant(2))
        self.assertEqual(BollingerBand(*args, output="upper"), BollingerBands(*args).upper)
        floor = Constant(1)
        self.assertEqual(BollingerBand(*args, "lower", floor), BollingerBands(*args, min_std=floor).lower)

    def test_saved_outputs_match_the_current_constructors(self) -> None:
        instrument = "COINBASE.MONUSD"
        trade = Trade(instrument)
        from monte.signals import EWCovariance, RollingRank

        nodes = {
            "TradeAttrImpulse": trade,
            "MarketDataCounter": MarketDataCounts(instrument),
            "TradePacketAccumulatorImpulse": TradePacket(instrument),
            "AggressorTradeImpulse": AggressorTrade(instrument),
            "BollingerBand": BollingerBands(trade.price, TimeClock(1), 20, 2.0),
        }
        split = {fn.__name__: fn for fn in (PriceForSize, PriceForNotional, PriceForRestingQuantity, BookField, BookActivityImpulse, EWCovariance, RollingRank)}
        root = Path(__file__).parent / "fixtures/signal_configs"
        for name in [*nodes, *split, "PassiveOFIImpulse", "BlockchainAttr", "TradeImpactImpulse", "Aggregate"]:
            with self.subTest(name=name):
                saved = json.loads((root / f"{name}.json").read_text())
                if name == "BookActivityImpulse":
                    from monte.signals.serde import _stored_id
                    template = saved["signals"][0]
                    for metric in ("gross_add", "gross_cancel", "net_liquidity", "bid_add", "ask_add", "bid_cancel", "ask_cancel"):
                        for unit in ("base", "notional", "normalized"):
                            entry = template | {"metric": metric, "unit": unit}
                            entry["id"] = _stored_id(entry)
                            if entry["id"] not in saved["output_signals"]:
                                saved["signals"].append(entry)
                                saved["output_signals"].append(entry["id"])
                loaded = deserialize_signal_closure(saved["signals"])
                if name in split:
                    from monte.signals.serde import _upgrade_signals
                    converted = _upgrade_signals(saved["signals"])
                    expected_nodes = {}
                specs = {s["id"]: s for s in saved["signals"]}
                for ref in saved["output_signals"]:
                    spec = specs[ref]
                    if name in split:
                        params = {k: v for k, v in spec.items() if k not in ("id", "type")}
                        for key in ("x", "y", "input", "clock"):
                            if key in params:
                                params[key] = loaded[params[key]]
                        expected = split[name](**params)
                        self.assertEqual(converted["aliases"][ref], expected.id)
                        expected_nodes.update((n.id, n.to_json()) for n in expected.closure())
                    elif name in ("PassiveOFIImpulse", "TradeImpactImpulse"):
                        params = {k: v for k, v in spec.items() if k not in ("id", "type")}
                        constructor = PassiveOFIImpulse if name == "PassiveOFIImpulse" else TradeImpactImpulse
                        expected = constructor(**params)
                    elif name == "Aggregate":
                        trigger = TimeClock(1) if spec["sample_signal"] else None
                        stats = RunningStats(MarketDataCounts(instrument).updates, trigger, spec["start_ns"])
                        expected = getattr(stats, spec["mode"])
                    elif name == "BlockchainAttr":
                        expected = BlockchainAttr(instrument, spec["attr"])
                    else:
                        expected = getattr(nodes[name], spec.get("attr") or spec.get("metric") or spec.get("mode") or spec["output"])
                    self.assertEqual(loaded[ref].id, expected.id)
                    self.assertEqual(loaded[ref].to_json(), expected.to_json())
                if name in split:
                    self.assertEqual({s["id"]: s for s in converted["signals"]}, expected_nodes)
                if name in nodes or name == "BlockchainAttr":
                    self.assertEqual(len({id(loaded[r]._node) for r in saved["output_signals"]}), 1)

                # Replay the original file in Rust and the closure reserialized by Python.
                outputs = [loaded[r] for r in saved["output_signals"]]
                current = SignalSamplingSpec(
                    signals=outputs, output_signals=outputs,
                    samplers=[BookSampler(instrument), TradeSampler(instrument)],
                    feed_settings={instrument: {"caps_book_depth": False}},
                    init_ts="2026-06-28T14:45:00 GMT", start_ts="2026-06-28T15:01:00 GMT",
                    end_ts="2026-06-28T15:01:35 GMT", output_format="csv",
                ).to_dict()
                with TemporaryDirectory() as tmp:
                    path = Path(tmp) / "samples.csv"
                    rows = []
                    for payload in (current, current | saved):
                        SignalSampling.run_json(
                            json.dumps(payload), output_path=path,
                            env={"MARKET_DATA_ROOT": root.parent / "market_data"},
                        )
                        rows.append(path.read_text().splitlines()[1:])
                    self.assertTrue(rows[0])
                    self.assertEqual(*rows)

    def test_saved_whole_float_prices_have_the_same_ids_as_integer_prices(self):
        from monte.signals.serde import _upgrade_signals

        instrument = "COINBASE.MONUSD"
        result = _upgrade_signals([
            {"type": "PriceForSize", "id": "first", "instrument": instrument, "target_qty": 20.0, "max_depth_bps": 2.0},
            {"type": "PriceForSize", "id": "second", "instrument": instrument, "target_qty": 20, "max_depth_bps": 2},
        ])
        price = PriceForSize(instrument, 20, max_depth_bps=2)
        self.assertEqual(result["aliases"], {"first": price.id, "second": price.id})
        self.assertEqual({s["id"]: s for s in result["signals"]}, {n.id: n.to_json() for n in price.closure()})

    def test_shared_integer_conversions_match_out_of_order_saved_formulas(self):
        from monte.signals import Blockchain, Now, ToNumber
        from monte.signals.serde import _upgrade_signals

        now, one = Now(), Constant(1)
        held = Hold(now, one)
        previous = PreviousPacket(held)
        counts = MarketDataCounts("COINBASE.MONUSD")
        chain = Blockchain("KURU2.MONUSDC")
        values = [now, one, held, previous, counts.updates, chain.transaction_index]
        total = LinearCombination([1] * len(values), values)
        formula = total + now
        self.assertEqual(held.name, "HoldInteger")
        self.assertEqual(held.input_signal, now)
        self.assertEqual(total.signals[2], ToNumber(held))
        self.assertEqual(formula.signals[1], ToNumber(now))
        self.assertEqual([n for n in formula.closure() if n == ToNumber(now)], [ToNumber(now)])
        self.assertEqual(RunningStats(one, now).sample_signal, ToNumber(now))

        # Neither consumer follows its producers in this file.
        saved = [
            formula.to_json() | {"signals": [total.id, now.id]},
            total.to_json() | {"signals": [v.id for v in values]},
            previous.to_json(), held.to_json(), chain.to_json(), counts.to_json(),
            one.to_json(), now.to_json(),
        ]
        converted = _upgrade_signals(saved)["signals"]
        lookup = {node["id"]: node for node in converted}
        output = next(node for node in converted if node["type"] == "Expression")
        mixed, timestamp = (lookup[ref] for ref in output["signals"])
        self.assertEqual(mixed["type"], "LinearCombination")
        self.assertEqual(lookup[mixed["signals"][0]], timestamp)
        for ref, value in zip(mixed["signals"], values, strict=True):
            source = lookup[ref]
            if value is one:
                self.assertEqual(source["type"], "Constant")
            else:
                self.assertEqual(source["type"], "ToNumber")
                node, _, field = source["input"].partition(".")
                self.assertEqual(lookup[node]["type"], value.name)
                self.assertEqual(field, value.id.partition(".")[2])

    def test_saved_statistics_use_upgraded_inputs_even_when_listed_first(self):
        from monte.signals import EWCovariance, RollingRank
        from monte.signals.serde import _upgrade_signals

        instrument = "COINBASE.MONUSD"
        clock = TimeClock(1)
        price = PriceForSize(instrument, 40)
        rank = RollingRank(price, clock, 3, "scaled")
        r2 = EWCovariance(price, rank, clock, half_life_s=10, min_var=1e-5, min_w_sum=2, output="r2")
        result = _upgrade_signals([
            {"type": "EWCovariance", "id": "r2", "x": "price", "y": "rank", "clock": clock.id,
             "half_life_s": 10.0, "min_var": 1e-5, "min_w_sum": 2.0, "output": "r2"},
            {"type": "RollingRank", "id": "rank", "input": "price", "clock": clock.id, "window": 3, "output": "scaled"},
            {"type": "PriceForSize", "id": "price", "instrument": instrument, "target_qty": 40},
            clock.to_json(),
        ])
        self.assertEqual(result["aliases"], {"r2": r2.id, "rank": rank.id, "price": price.id})
        self.assertEqual({s["id"]: s for s in result["signals"]}, {n.id: n.to_json() for n in r2.closure()})

    def test_only_old_files_need_the_upgrade_binary(self) -> None:
        trade = Trade("COINBASE.MONUSD")
        saved = Path(__file__).parent / "fixtures/signal_configs/TradeAttrImpulse.json"
        specs = json.loads(saved.read_text())["signals"]
        with patch.dict(os.environ, {"MONTE_SIGNAL_SAMPLING_BINARY": "/missing/signal_sampling"}):
            self.assertEqual(deserialize_signal(trade.price.id, [trade.to_json()]), trade.price)
            with self.assertRaisesRegex(ValueError, "old signal format.*MONTE_SIGNAL_SAMPLING_BINARY.*--upgrade-signals"):
                deserialize_signal_closure(specs)
            specs[0]["instrument"] = "EX.B"
            with self.assertRaisesRegex(ValueError, "id mismatch"):
                deserialize_signal_closure(specs)

    def test_only_inputs_resolve_signal_references(self) -> None:
        trade = Trade("EX.A")
        for key in (trade.price.id, Constant(1).id):
            scalar = ExternalScalar("EX.B", key)
            self.assertEqual(deserialize_signal(scalar.id, [scalar.to_json(), trade.to_json()]), scalar)
        for ref in (trade.id, f"{trade.id}.bogus"):
            with self.assertRaisesRegex(ValueError, "price.*quantity"):
                deserialize_signal(ref, [trade.to_json()])

    def test_deserialize_rejects_id_mismatch(self) -> None:
        midpoint = Midpoint("COINBASE.MONUSD")
        spec = midpoint.to_json()
        spec["instrument"] = "OKX.MONUSDT"

        with self.assertRaisesRegex(ValueError, "id mismatch"):
            deserialize_signal_closure([spec])

    def test_loads_strategy_payload_using_actor_valuation(self) -> None:
        valuation = Midpoint("COINBASE.MONUSD")
        quoter = Quoter(
            valuation=valuation,
            instrument="KURU1.MONUSDC",
            quantity=1000,
            iterations_widen=3,
            iterations_max=3,
            baseline_edge_bps=0.5,
            prop_skew_entry=0,
            prop_skew_exit=0,
            prop_maintain=0,
        )
        strategy = Strategy(
            actors=[quoter],
            pnl_mark_signal=Midpoint("KURU1.MONUSDC"),
            pnl_monitor_params={"drawdown_reduce": 500, "drawdown_shutdown": 1000},
        )

        self.assertEqual(signal_from_dict(strategy.to_dict()), valuation)

    def test_load_rejects_missing_root_signal(self) -> None:
        valuation = Midpoint("COINBASE.MONUSD")

        with self.assertRaisesRegex(ValueError, "missing root signal spec"):
            signal_from_dict({"valuation_id": valuation.id, "signals": []})

    def test_load_rejects_missing_referenced_signal(self) -> None:
        child = Midpoint("COINBASE.MONUSD")
        valuation = LinearCombination(weights=[1.0], signals=[child])
        payload = {
            "valuation_id": valuation.id,
            "signals": [
                {
                    "id": valuation.id,
                    "type": "LinearCombination",
                    "weights": [1.0],
                    "signals": [child.id],
                }
            ],
        }

        with self.assertRaisesRegex(ValueError, "missing signal spec"):
            signal_from_dict(json.loads(json.dumps(payload)))

    def test_signal_sampling_spec_serializes_archive_feed_settings(self) -> None:
        mid = Midpoint("BINANCE.BTCUSDT")
        spec = SignalSamplingSpec(
            signals=[mid],
            samplers=[ClockSampler(interval_ms=1000)],
            output_signals=[mid],
            feed_settings={
                "BINANCE.BTCUSDT": {
                    "archive_source": "external",
                    "archive_channel": "bbo",
                }
            },
        )
        payload = json.loads(spec.to_json())
        self.assertEqual(
            payload["feed_settings"],
            {
                "BINANCE.BTCUSDT": {
                    "archive_source": "external",
                    "archive_channel": "bbo",
                }
            },
        )


if __name__ == "__main__":
    unittest.main()
