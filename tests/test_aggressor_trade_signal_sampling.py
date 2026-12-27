"""Signal sampling test for AggressorTradeImpulse on BINANCE.MONUSDTP.

Samples every trade fill via ImpulseSampler on AggressorTradeImpulse(INSTRUMENT).notional
alongside sibling AggressorTradeImpulse attributes (count, quantity,
signed_quantity, average_price, buy_notional, sell_notional, side,
aggressor_key) and market context (top-of-book bid/ask and TradeAttrImpulse),
verifying both running multi-fill accumulation and sibling-signal sampling
consistency.
"""
import csv
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from monte.signal_sampling import (
    BookSampler,
    ImpulseSampler,
    SignalSampling,
    SignalSamplingSpec,
    TradeSampler,
)
from monte.signals import (
    AggressorTradeImpulse,
    BookField,
    TradeAttrImpulse,
)
from tests.signal_sampling_fixture import assert_matches_fixture

ROOT = Path(__file__).resolve().parents[1]
FIXTURES = ROOT / "tests/fixtures"
STEM = "binance_perp_monusdt_aggressor_trade_2026-06-23_090100_090500"
INSTRUMENT = "BINANCE.MONUSDTP"
INIT_TS = "2026-06-23T09:00:00Z"
START_TS = "2026-06-23T09:01:00Z"
END_TS = "2026-06-23T09:05:00Z"

context = [
    BookField(INSTRUMENT, "bid", "price", 0),
    BookField(INSTRUMENT, "bid", "quantity", 0),
    BookField(INSTRUMENT, "ask", "quantity", 0),
    BookField(INSTRUMENT, "ask", "price", 0),
    TradeAttrImpulse(INSTRUMENT).price,
    TradeAttrImpulse(INSTRUMENT).signed_quantity,
]

agg_attrs = (
    "aggressor_key",
    "count",
    "side",
    "quantity",
    "signed_quantity",
    "notional",
    "buy_notional",
    "sell_notional",
    "average_price",
    "min_price",
    "max_price",
)
sweep = AggressorTradeImpulse(INSTRUMENT)
agg = {attr: getattr(sweep, attr) for attr in agg_attrs}
sampler = ImpulseSampler(agg["notional"])


def sampling_spec(output_path: Path) -> SignalSamplingSpec:
    output_signals = [*context, *(agg[attr] for attr in agg_attrs)]
    return SignalSamplingSpec(
        name=STEM,
        signals=output_signals,
        output_signals=output_signals,
        samplers=[sampler],
        init_ts=INIT_TS,
        start_ts=START_TS,
        end_ts=END_TS,
        output_path=str(output_path),
        output_format="csv",
    )


class AggressorTradeSignalSamplingTest(unittest.TestCase):
    def test_aggressor_outputs_at_packet_end(self) -> None:
        trade = TradeSampler(INSTRUMENT)
        outputs = list(agg.values())
        totals = {"count", "quantity", "signed_quantity", "notional", "buy_notional", "sell_notional"}
        reset = ["0" if attr in totals else "" for attr in agg_attrs]
        with TemporaryDirectory() as tmp:
            path = Path(tmp) / "packets.csv"
            spec = SignalSamplingSpec(
                signals=outputs,
                output_signals=outputs,
                samplers=[BookSampler(INSTRUMENT), trade],
                init_ts=INIT_TS,
                start_ts=START_TS,
                end_ts=END_TS,
                output_path=str(path),
                output_format="csv",
            )
            SignalSampling.run(spec, env={"MARKET_DATA_ROOT": FIXTURES / "market_data"})
            with path.open(newline="") as f, (FIXTURES / f"{STEM}.csv").open(newline="") as ref:
                prints = csv.DictReader(ref)
                quiet_after_trade = False
                printed = False
                for row in csv.DictReader(f):
                    if row[trade.id] == "1":
                        fill = next(prints)
                        self.assertEqual(row["timestamp"], fill["timestamp"])
                        expected = [fill[s.id] for s in outputs]
                        printed = True
                    else:
                        expected = reset
                        quiet_after_trade |= printed
                    self.assertEqual([row[s.id] for s in outputs], expected, row["timestamp"])
                self.assertIsNone(next(prints, None))
                self.assertTrue(quiet_after_trade)

    def test_aggressor_trade_impulse_sampling_and_multi_fill_grouping(self) -> None:
        with TemporaryDirectory() as tmp:
            out_csv = Path(tmp) / f"{STEM}.csv"
            spec = sampling_spec(out_csv)
            SignalSampling.run(
                spec,
                env={"MARKET_DATA_ROOT": FIXTURES / "market_data"},
            )

            with out_csv.open(newline="") as f:
                rows = list(csv.DictReader(f))

            # Must have at least 200 sampled rows per docs/core-workflow/writing-a-new-signal.md.
            self.assertGreaterEqual(len(rows), 200)

            key_col = agg["aggressor_key"].id
            cnt_col = agg["count"].id
            qty_col = agg["quantity"].id
            not_col = agg["notional"].id
            side_col = agg["side"].id
            buy_not_col = agg["buy_notional"].id
            sell_not_col = agg["sell_notional"].id

            multi_fill_rows = 0
            prev_key = None
            prev_cnt = 0.0
            prev_qty = 0.0
            for row in rows:
                key = row[key_col]
                cnt = float(row[cnt_col])
                qty = float(row[qty_col])
                notional = float(row[not_col])
                side = float(row[side_col])
                buy_not = float(row[buy_not_col])
                sell_not = float(row[sell_not_col])

                self.assertNotEqual(key, "")
                self.assertGreaterEqual(cnt, 1.0)
                self.assertGreater(qty, 0.0)
                self.assertGreater(notional, 0.0)
                if side > 0:
                    self.assertAlmostEqual(buy_not, notional, places=6)
                    self.assertEqual(sell_not, 0.0)
                else:
                    self.assertAlmostEqual(sell_not, notional, places=6)
                    self.assertEqual(buy_not, 0.0)

                if key == prev_key:
                    self.assertEqual(cnt, prev_cnt + 1.0)
                    self.assertGreater(qty, prev_qty)
                    multi_fill_rows += 1
                else:
                    self.assertEqual(cnt, 1.0)

                prev_key = key
                prev_cnt = cnt
                prev_qty = qty

            # Confirm multi-fill aggressors actually combined on real recorded data.
            self.assertGreater(multi_fill_rows, 0)

            assert_matches_fixture(
                self,
                out_csv.read_text(),
                FIXTURES / f"{STEM}.csv",
            )


if __name__ == "__main__":
    unittest.main()
