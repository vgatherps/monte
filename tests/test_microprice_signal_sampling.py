"""Sample `Microprice` on synthetic Hyperliquid MON perpetual data.

Rows come from every book packet and every trade over the fixture's 74
seconds. Prices print in ticks of 0.000001, since sample tables print six
decimals and the microprice moves by fractions of a tick.

Signal sampling replays a recorded book, which never shows a strategy's own
orders, so `exclude_own_orders` has nothing to take off: both settings print
the same value. The Rust signal also matches the same formula composed from
`BookField`s.
"""
import csv
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from monte.signal_sampling import (
    BookSampler, SignalSampling, SignalSamplingSpec, TradeSampler,
)
from monte.signals import (
    BookField, Cond, Expression, Invalid, Microprice, Midpoint, TradeAttrImpulse,
)
from tests.signal_sampling_fixture import assert_matches_fixture

ROOT = Path(__file__).resolve().parents[1]
FIXTURES = ROOT / "tests/fixtures"
STEM = "hyperliquid_perp_monusdcp_microprice_2026-06-02_165726_165842"
INSTRUMENT = "HYPERLIQUID.MONUSDCP"
TICKS = 1_000_000

BID = BookField(INSTRUMENT, "bid", "price", 0)
BID_QUANTITY = BookField(INSTRUMENT, "bid", "quantity", 0)
ASK_QUANTITY = BookField(INSTRUMENT, "ask", "quantity", 0)
ASK = BookField(INSTRUMENT, "ask", "price", 0)


def in_ticks(signal):
    return Expression(f"s0 * {TICKS}", [signal])


MIDPOINT_TICKS = in_ticks(Midpoint(INSTRUMENT))
MICROPRICE_TICKS = in_ticks(Microprice(INSTRUMENT))
WITHOUT_OWN_TICKS = in_ticks(Microprice(INSTRUMENT, exclude_own_orders=True))
# The formula composed from `BookField`s, guarded like `Microprice`: both
# sides rest and the book is not crossed.
COMPOSED_TICKS = in_ticks(
    Cond(
        Expression(
            "(min(s0, s1, s2, s3) > 0) * (s3 >= s0)",
            [BID, BID_QUANTITY, ASK_QUANTITY, ASK],
        ),
        Expression(
            "(s0 * s2 + s3 * s1) / (s1 + s2)", [BID, BID_QUANTITY, ASK_QUANTITY, ASK]
        ),
        Invalid(),
    )
)


def sampling_spec(output_path):
    fields = [
        BID,
        BID_QUANTITY,
        ASK_QUANTITY,
        ASK,
        TradeAttrImpulse(INSTRUMENT).signed_quantity,
        TradeAttrImpulse(INSTRUMENT).price,
        MIDPOINT_TICKS,
        MICROPRICE_TICKS,
        WITHOUT_OWN_TICKS,
        COMPOSED_TICKS,
    ]
    return SignalSamplingSpec(
        signals=fields,
        output_signals=fields,
        samplers=[BookSampler(INSTRUMENT), TradeSampler(instrument=INSTRUMENT)],
        start_ts="2026-06-02T16:57:26 GMT",
        end_ts="2026-06-02T16:58:42 GMT",
        output_path=str(output_path),
        output_format="csv",
    )


class MicropriceSignalSamplingTests(unittest.TestCase):
    def test_microprice_sampling(self):
        with TemporaryDirectory() as tmp:
            output = Path(tmp) / "samples.csv"
            SignalSampling.run(
                sampling_spec(output),
                env={"MARKET_DATA_ROOT": FIXTURES / "market_data"},
            )
            expected = FIXTURES / f"{STEM}.csv"
            assert_matches_fixture(self, output.read_text(), expected)

    def test_fixture_values_match_their_definition(self):
        with (FIXTURES / f"{STEM}.csv").open() as handle:
            rows = list(csv.DictReader(handle))
        self.assertGreaterEqual(len(rows), 200)

        columns = {
            BID.id: "best_bid_price_0",
            BID_QUANTITY.id: "best_bid_quantity_0",
            ASK_QUANTITY.id: "best_ask_quantity_0",
            ASK.id: "best_ask_price_0",
        }

        def number(row, signal):
            value = row[columns.get(signal.id, signal.id)]
            return float(value) if value not in ("", "nan") else None

        leaned = set()
        for row in rows:
            bid, ask = number(row, BID), number(row, ASK)
            bid_quantity = number(row, BID_QUANTITY)
            ask_quantity = number(row, ASK_QUANTITY)
            microprice = number(row, MICROPRICE_TICKS)
            # Nothing of ours is on a recorded book.
            self.assertEqual(number(row, WITHOUT_OWN_TICKS), microprice, row)
            composed = number(row, COMPOSED_TICKS)
            if microprice is None:
                self.assertIsNone(composed, row)
                continue
            self.assertAlmostEqual(microprice, composed, places=5)
            self.assertAlmostEqual(
                microprice,
                (bid * ask_quantity + ask * bid_quantity)
                / (bid_quantity + ask_quantity)
                * TICKS,
                places=3,
            )
            self.assertLessEqual(bid * TICKS, microprice + 1e-6)
            self.assertLessEqual(microprice, ask * TICKS + 1e-6)
            midpoint = number(row, MIDPOINT_TICKS)
            if bid_quantity != ask_quantity:
                # It leans toward the side with less resting quantity.
                self.assertEqual(microprice < midpoint, bid_quantity < ask_quantity, row)
                leaned.add(bid_quantity < ask_quantity)
        # The window has both a thinner bid and a thinner ask.
        self.assertEqual(leaned, {True, False})


if __name__ == "__main__":
    unittest.main()
