from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from monte.signal_sampling import (
    ClockSampler, EOPSignalSampler, ImpulseSampler, SignalLookahead,
    SignalSampling, SignalSamplingSpec, TradeSampler,
)
from monte.signals import (
    Accumulator, Constant, EMA, Expression, TimeClock, TradeAttrImpulse,
    TradePacketAccumulatorImpulse,
)
from tests.signal_sampling_fixture import assert_matches_fixture

FIXTURES = Path(__file__).resolve().parent / "fixtures"
INSTRUMENT = "BINANCE.MONUSDTP"


class PropagationSignalSamplingTests(unittest.TestCase):
    def sample(self, fixture, fields, samplers, *, lookaheads=()):
        with TemporaryDirectory() as tmp:
            output = Path(tmp) / "samples.csv"
            spec = SignalSamplingSpec(
                signals=fields,
                output_signals=fields,
                samplers=samplers,
                lookaheads=list(lookaheads),
                start_ts="2026-06-23T09:00:00 GMT",
                end_ts="2026-06-23T09:00:06 GMT",
                output_path=str(output),
                output_format="csv",
            )
            SignalSampling.run(spec, env={"MARKET_DATA_ROOT": FIXTURES / "market_data"})
            assert_matches_fixture(self, output.read_text(), FIXTURES / fixture, min_rows=2)

    def test_nested_expressions_during_and_at_end_of_packet(self):
        qty = TradeAttrImpulse(INSTRUMENT, "signed_quantity")
        offset = Expression("s0 - 1000", [qty])
        nested = Expression("abs(s0) + 1", [offset])
        # The first valid product is -0. A change to +0 alone does not publish it.
        zero = Expression("0 * s0", [offset])
        total = Accumulator(qty, qty)
        clock = Expression("2 * s0", [total])
        self.sample(
            "nested_expression_sampling.csv",
            [qty, offset, nested, zero, total, clock],
            [TradeSampler(INSTRUMENT, intra_packet=True), ImpulseSampler(nested),
             EOPSignalSampler(nested, 1000, "absolute")],
            lookaheads=[SignalLookahead(
                observation_signal=nested, clock_signal=clock, threshold_signal=Constant(1),
            )],
        )

    def test_clocked_ema_reads_accumulated_trade_quantity(self):
        qty = TradePacketAccumulatorImpulse(INSTRUMENT, "quantity")
        total = Accumulator(qty, qty)
        ema = EMA(input=total, clock=TimeClock(1), length=Constant(3))
        self.sample("clocked_ema_accumulator.csv", [total, ema], [ClockSampler(1000)])
