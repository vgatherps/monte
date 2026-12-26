import unittest

import monte.signals as s


TREE = {
    "default_left": (1, 0, True),
    "left_children": (1, -1, -1),
    "right_children": (2, -1, -1),
    "split_indices": (0, -1, -1),
    "split_conditions": (0.123456789, -0.0, 3),
    "gain": 7,
}


class SignalIdTests(unittest.TestCase):
    def test_signal_ids(self) -> None:
        instrument = "OKX.MONUSDT"
        price = s.Midpoint(instrument)
        clock = s.TimeClock(1)
        length = s.Constant(10)
        weight = s.Constant(2)
        diff = s.BookDiff(instrument)
        ofi = s.PassiveOFI(diff, 0.5, "cancel")
        leaf = {"split_indices": [0], "split_conditions": [-2], "left_children": [-1],
                "right_children": [-1], "default_left": [False]}
        for signal, expected in (
            (s.Signal("Custom"), "Custom:44136fa355b3678a"),
            (s.Midpoint("KURU.MONUSDC"), "Midpoint:4baf73db748e8dda"),
            (s.Midpoint(instrument), "Midpoint:9a12c891e6d911b0"),
            (s.Microprice(instrument, True), "Microprice:234bcc970d9946ff"),
            (s.BookField(instrument, "ask", "quantity", 2, True), "BookField:24cb923965082ef4"),
            (s.PriceForSize(instrument, 2.0, "bid", False, 15.0), "PriceForSize:81799e21eec85d80"),
            (s.PriceForNotional(instrument, 100.0, "ask", False, 20.0), "PriceForNotional:8bf9aab06e563b08"),
            (s.PriceForRestingQuantity(instrument, 15.0, "bid", 3, 20.0), "PriceForRestingQuantity:9e98d4253ccd5aab"),
            (s.BookDiff(instrument), "BookDiff:def037a745d87a16"),
            (s.BookDiff(instrument, 12.0, "normalized", False, 5.0, 3), "BookDiff:6a53f7a0cbbc245c"),
            (s.PassiveOFI(diff=diff, power=1.0, output="net"), "PassiveOFI:2f5b5e8e4d7fe46f"),
            (ofi.queue_add, "PassiveOFI:343db09c135e30a0"),
            (s.PassiveOFIImpulse(instrument, 12.0, "base", "queue_add", False, 3.0, 4, 2.0), "PassiveOFIImpulse:01600790fdfc48a1"),
            (s.Invalid(), "Invalid:44136fa355b3678a"),
            (s.Now(), "Now:44136fa355b3678a"),
            (s.Constant(2), "Constant:49c987621f206f09"),
            (s.Constant(2.0), "Constant:fbc786c7adbdd061"),
            (s.TimeClock(1), "TimeClock:1980eeb3d9637145"),
            (s.TimeLag(price, 1), "TimeLag:596e43ccdcdd0eb3"),
            (s.TimeToExpiry(18446744073, "seconds"), "TimeToExpiry:140e1eb32f6e0833"),
            (s.ImpliedApy(price, 2000000000, True), "ImpliedApy:1503ad872d0b8459"),
            (s.Accumulator(price, clock), "Accumulator:cd8cb0df07a0289a"),
            (s.Aggregate(price, "delta", clock, 42), "Aggregate:c99287c4f6bf183b"),
            (s.Hold(price, clock), "Hold:37c7251e6d88984a"),
            (s.PreviousPacket(price), "PreviousPacket:84b72b5908fc695a"),
            (s.Cond(clock, price, s.Invalid()), "Cond:d5c708041df703e7"),
            (s.EMA(price, clock, length), "EMA:a91a26d36e2a4afa"),
            (s.WeightedEMA(price, weight, clock, length), "WeightedEMA:43e27cb700987c40"),
            (s.VolumeClockedEMA(price, weight, length, True), "VolumeClockedEMA:876de81a6f040981"),
            (s.BollingerBand(price, clock, length, weight, "upper"), "BollingerBand:bf834cd986bcddbb"),
            (s.LinearCombination((1, 2, -0.0), (price, weight, price)), "LinearCombination:3fc0b530db1e6caa"),
            (s.TreeEnsemble([price], [TREE]), "TreeEnsemble:c1817340d1be434e"),
            (s.TreeEnsemble((price, weight), (leaf, TREE), 2, "logistic", True, clock), "TreeEnsemble:23d160d53198c9d8"),
            (s.Expression("s0 + s1", (price, weight)), "Expression:3314b3538454fff3"),
            (s.BlockchainAttr(instrument, "BlockNumber"), "BlockchainAttr:7e4c28f5057ae243"),
            (s.CandleField(instrument, "open"), "CandleField:ff44ed2d11a70762"),
            (s.MarketDataCounter(instrument, "packets"), "MarketDataCounter:852e582851d5f9c1"),
            (s.ExternalScalar(" OKX.MONUSDT ", " funding "), "ExternalScalar:e0d229c86b18c93e"),
            (s.TradeAttrImpulse(instrument, "quantity"), "TradeAttrImpulse:5653ea733c32ae61"),
            (s.TradePacketAccumulatorImpulse(instrument, "average_price"), "TradePacketAccumulatorImpulse:f606a1289c08fbf0"),
            (s.AggressorTradeImpulse(instrument=instrument, attr="aggressor_key"), "AggressorTradeImpulse:d47fc16b1828428e"),
            (s.TradeImpactImpulse(instrument, "impact_bps", 2), "TradeImpactImpulse:4c200e7deeeb9637"),
        ):
            with self.subTest(signal=expected):
                self.assertEqual(signal.id, expected)
