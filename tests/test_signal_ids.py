import json
import unittest

from monte.signal_families.book import (
    get_midpoint_signal,
    get_pfn_signals,
    get_pfrq_signals,
    get_pfs_signals,
)
from monte.signal_families.relative_price import (
    get_relative_price_signals_auto_ratio,
    get_relative_price_signals_static_ratio,
)
from monte.signal_families.trade_price import (
    get_event_weighted_ema_trade_price_signals,
    get_volume_clocked_ema_trade_price_signals,
)
from monte.signal_families.trade_volume import get_trade_flow_imbalance_signals
from monte.signals import (
    Accumulator,
    Aggregate,
    AggressorTradeImpulse,
    BlockchainAttr,
    BollingerBand,
    BookDiff,
    BookField,
    CandleField,
    Cond,
    Constant,
    EMA,
    Expression,
    ExternalScalar,
    Hold,
    ImpliedApy,
    Invalid,
    LinearCombination,
    MarketDataCounter,
    Microprice,
    Midpoint,
    Now,
    PassiveOFI,
    PassiveOFIImpulse,
    PreviousPacket,
    PriceForNotional,
    PriceForRestingQuantity,
    PriceForSize,
    Signal,
    TimeClock,
    TimeLag,
    TimeToExpiry,
    TradeAttrImpulse,
    TradeImpactImpulse,
    TradePacketAccumulatorImpulse,
    TreeEnsemble,
    VolumeClockedEMA,
    WeightedEMA,
    deserialize_signal,
)

TREE = {
    "default_left": (1, 0, True),
    "left_children": (1, -1, -1),
    "right_children": (2, -1, -1),
    "split_indices": (0, -1, -1),
    "split_conditions": (0.123456789, -0.0, 3),
    "gain": 7,
}


class SignalIdTests(unittest.TestCase):
    def test_signal_ids_and_params(self) -> None:
        instrument = "OKX.MONUSDT"
        price = Midpoint(instrument)
        clock = TimeClock(1)
        length = Constant(10)
        weight = Constant(2)
        diff = BookDiff(instrument)
        ofi = PassiveOFI(diff, 0.5, "cancel")
        leaf = {
            "split_indices": [0],
            "split_conditions": [-2],
            "left_children": [-1],
            "right_children": [-1],
            "default_left": [False],
        }
        legacy = [
            {"id": "Midpoint:529a053ffdbe883e", "type": "Midpoint", "instrument": "KURU.MONUSDC"},
            {
                "id": "PreviousPacket:3f7df73e63587eb1",
                "type": "PreviousPacket",
                "input_signal": "Midpoint:529a053ffdbe883e",
            },
        ]

        cases = (
            (Signal("Custom"), "Custom:44136fa355b3678a", b'{}'),
            (
                Signal("Custom", {"instruments": ["KURU.MONUSDC", instrument], "child": price}),
                "Custom:f931afaf56f6b017",
                b'{"child":"Midpoint:9a12c891e6d911b0",'
                b'"instruments":["KURU1.MONUSDC","OKX.MONUSDT"]}',
            ),
            (
                Signal(
                    name="Custom", params={"fees_bps": {"KURU.MONUSDC": 1}, "key": "KURU.MONUSDC"}
                ),
                "Custom:1a70758c8ecf7b3b",
                b'{"fees_bps":{"KURU1.MONUSDC":1},"key":"KURU.MONUSDC"}',
            ),
            (
                Midpoint("KURU.MONUSDC"),
                "Midpoint:4baf73db748e8dda",
                b'{"instrument":"KURU1.MONUSDC"}',
            ),
            (
                Midpoint("KURU1.MONUSDC"),
                "Midpoint:4baf73db748e8dda",
                b'{"instrument":"KURU1.MONUSDC"}',
            ),
            (
                deserialize_signal("PreviousPacket:3f7df73e63587eb1", legacy),
                "PreviousPacket:cfa6539025794d7a",
                b'{"input_signal":"Midpoint:4baf73db748e8dda"}',
            ),
            (
                PreviousPacket(Midpoint("KURU1.MONUSDC")),
                "PreviousPacket:cfa6539025794d7a",
                b'{"input_signal":"Midpoint:4baf73db748e8dda"}',
            ),

            (Midpoint(instrument), "Midpoint:9a12c891e6d911b0", b'{"instrument":"OKX.MONUSDT"}'),
            (
                Midpoint(instrument, True),
                "Midpoint:234bcc970d9946ff",
                b'{"exclude_own_orders":true,"instrument":"OKX.MONUSDT"}',
            ),
            (
                Midpoint(instrument=instrument, exclude_own_orders=False),
                "Midpoint:9a12c891e6d911b0",
                b'{"instrument":"OKX.MONUSDT"}',
            ),
            (
                Microprice(instrument),
                "Microprice:9a12c891e6d911b0",
                b'{"instrument":"OKX.MONUSDT"}',
            ),
            (
                Microprice(instrument, True),
                "Microprice:234bcc970d9946ff",
                b'{"exclude_own_orders":true,"instrument":"OKX.MONUSDT"}',
            ),
            (
                Microprice(instrument=instrument, exclude_own_orders=False),
                "Microprice:9a12c891e6d911b0",
                b'{"instrument":"OKX.MONUSDT"}',
            ),
            (
                BookField(instrument, "bid", "price"),
                "BookField:3f4508188c99df9b",
                b'{"field":"price","instrument":"OKX.MONUSDT","level":0,"side":"bid"}',
            ),
            (
                BookField(instrument, "ask", "quantity", 2, True),
                "BookField:24cb923965082ef4",
                b'{"exclude_own_orders":true,"field":"quantity","instrument":"OKX.MONUSDT",'
                b'"level":2,"side":"ask"}',
            ),
            (
                BookField(instrument=instrument, side="bid", field="near_price", level=1),
                "BookField:2ee1947023245a3f",
                b'{"field":"near_price","instrument":"OKX.MONUSDT","level":1,"side":"bid"}',
            ),
            (
                BookField(instrument, "ask", "far_price", 0, False),
                "BookField:1be2061853738ef0",
                b'{"field":"far_price","instrument":"OKX.MONUSDT","level":0,"side":"ask"}',
            ),
            (
                BookField(instrument, "bid", "price", 0.0),
                "BookField:f11353202bc1fbc5",
                b'{"field":"price","instrument":"OKX.MONUSDT","level":0.0,"side":"bid"}',
            ),

            (
                PriceForSize(instrument, 2),
                "PriceForSize:d81c628573f4c19b",
                b'{"instrument":"OKX.MONUSDT","invalid_if_out_of_size":true,"metric":"mean",'
                b'"target_qty":2}',
            ),
            (
                PriceForSize(instrument=instrument, target_qty=2.0, max_depth_bps=None),
                "PriceForSize:c212967f6b4c2fc9",
                b'{"instrument":"OKX.MONUSDT","invalid_if_out_of_size":true,"metric":"mean",'
                b'"target_qty":2.0}',
            ),
            (
                PriceForSize(instrument, 2.0, "bid", False, 15.0),
                "PriceForSize:81799e21eec85d80",
                b'{"instrument":"OKX.MONUSDT","invalid_if_out_of_size":false,"max_depth_bps":15,'
                b'"metric":"bid","target_qty":2.0}',
            ),
            (
                PriceForSize(instrument, 2, "ask", True, 0.25),
                "PriceForSize:0f721a46107a150c",
                b'{"instrument":"OKX.MONUSDT","invalid_if_out_of_size":true,"max_depth_bps":0.25,'
                b'"metric":"ask","target_qty":2}',
            ),
            (
                PriceForSize(instrument, 2, max_depth_bps=-0.0),
                "PriceForSize:19b834e76d1635de",
                b'{"instrument":"OKX.MONUSDT","invalid_if_out_of_size":true,"max_depth_bps":0,'
                b'"metric":"mean","target_qty":2}',
            ),
            (
                PriceForNotional(instrument, 100),
                "PriceForNotional:44b56ec7a41f4265",
                b'{"instrument":"OKX.MONUSDT","invalid_if_out_of_size":true,"metric":"mean",'
                b'"target_notional":100}',
            ),
            (
                PriceForNotional(instrument=instrument, target_notional=100.0, max_depth_bps=None),
                "PriceForNotional:8d74cc50efa3151c",
                b'{"instrument":"OKX.MONUSDT","invalid_if_out_of_size":true,"metric":"mean",'
                b'"target_notional":100.0}',
            ),
            (
                PriceForNotional(instrument, 100.0, "ask", False, 20.0),
                "PriceForNotional:8bf9aab06e563b08",
                b'{"instrument":"OKX.MONUSDT","invalid_if_out_of_size":false,"max_depth_bps":20,'
                b'"metric":"ask","target_notional":100.0}',
            ),
            (
                PriceForNotional(instrument, 100, "bid", True, 1.5),
                "PriceForNotional:dcdc6b4001bce629",
                b'{"instrument":"OKX.MONUSDT","invalid_if_out_of_size":true,"max_depth_bps":1.5,'
                b'"metric":"bid","target_notional":100}',
            ),
            (
                PriceForRestingQuantity(instrument, 15),
                "PriceForRestingQuantity:e0c79b83b8ef94a8",
                b'{"instrument":"OKX.MONUSDT","levels":1,"max_depth_bps":15,"metric":"mean"}',
            ),
            (
                PriceForRestingQuantity(instrument=instrument, max_depth_bps=15.0, max_size=None),
                "PriceForRestingQuantity:9b8dd312968e7b25",
                b'{"instrument":"OKX.MONUSDT","levels":1,"max_depth_bps":15.0,"metric":"mean"}',
            ),
            (
                PriceForRestingQuantity(instrument, 15.0, "bid", 3, 20.0),
                "PriceForRestingQuantity:9e98d4253ccd5aab",
                b'{"instrument":"OKX.MONUSDT","levels":3,"max_depth_bps":15.0,"max_size":20.0,'
                b'"metric":"bid"}',
            ),
            (
                PriceForRestingQuantity(instrument, 15.0, "bid", 3, 20),
                "PriceForRestingQuantity:adcabae20c33d601",
                b'{"instrument":"OKX.MONUSDT","levels":3,"max_depth_bps":15.0,"max_size":20,'
                b'"metric":"bid"}',
            ),
            (
                PriceForRestingQuantity(instrument, -0.0, "ask"),
                "PriceForRestingQuantity:0cb6402e08279d60",
                b'{"instrument":"OKX.MONUSDT","levels":1,"max_depth_bps":-0.0,"metric":"ask"}',
            ),
            (
                PriceForSize(instrument, 0),
                "PriceForSize:7b5ac2c974d233f6",
                b'{"instrument":"OKX.MONUSDT","invalid_if_out_of_size":true,"metric":"mean",'
                b'"target_qty":0}',
            ),
            (
                PriceForNotional(instrument, -1),
                "PriceForNotional:d515886b2c5099fe",
                b'{"instrument":"OKX.MONUSDT","invalid_if_out_of_size":true,"metric":"mean",'
                b'"target_notional":-1}',
            ),

            (
                BookDiff(instrument),
                "BookDiff:def037a745d87a16",
                b'{"band_bps":15,"instrument":"OKX.MONUSDT","passive_only":true,"unit":"notional"}',
            ),
            (
                BookDiff(instrument, 12.0, "normalized", False, 5.0, 3),
                "BookDiff:6a53f7a0cbbc245c",
                b'{"band_bps":12,"decay_bps":5,"instrument":"OKX.MONUSDT","levels":3,'
                b'"passive_only":false,"unit":"normalized"}',
            ),
            (
                BookDiff(instrument=instrument, band_bps=1.25, unit="base", decay_bps=0.5),
                "BookDiff:a1aef03677a65969",
                b'{"band_bps":1.25,"decay_bps":0.5,"instrument":"OKX.MONUSDT","passive_only":true,'
                b'"unit":"base"}',
            ),
            (
                BookDiff(instrument, -0.0, decay_bps=None, levels=None),
                "BookDiff:8f136c3c6fa85ed8",
                b'{"band_bps":0,"instrument":"OKX.MONUSDT","passive_only":true,"unit":"notional"}',
            ),
            (
                BookDiff(instrument, levels=2),
                "BookDiff:ef998eebf1975506",
                b'{"band_bps":15,"instrument":"OKX.MONUSDT","levels":2,"passive_only":true,'
                b'"unit":"notional"}',
            ),
            (
                PassiveOFI(diff),
                "PassiveOFI:2f5b5e8e4d7fe46f",
                b'{"diff":"BookDiff:def037a745d87a16","output":"net"}',
            ),
            (
                PassiveOFI(diff, 2.0, "queue_cancel"),
                "PassiveOFI:3ab1cff446f001f9",
                b'{"diff":"BookDiff:def037a745d87a16","output":"queue_cancel","power":2}',
            ),
            (
                PassiveOFI(diff=diff, power=1.0, output="net"),
                "PassiveOFI:2f5b5e8e4d7fe46f",
                b'{"diff":"BookDiff:def037a745d87a16","output":"net"}',
            ),
            (
                PassiveOFI(diff, -0.0),
                "PassiveOFI:eb46b7e13816feb7",
                b'{"diff":"BookDiff:def037a745d87a16","output":"net","power":0}',
            ),
            (
                PassiveOFI(diff, 0.5, "cancel"),
                "PassiveOFI:31eeb55760943937",
                b'{"diff":"BookDiff:def037a745d87a16","output":"cancel","power":0.5}',
            ),
            (
                ofi.net,
                "PassiveOFI:865f1d5d77430c69",
                b'{"diff":"BookDiff:def037a745d87a16","output":"net","power":0.5}',
            ),
            (
                ofi.add,
                "PassiveOFI:16015e5540f4bd76",
                b'{"diff":"BookDiff:def037a745d87a16","output":"add","power":0.5}',
            ),
            (
                ofi.cancel,
                "PassiveOFI:31eeb55760943937",
                b'{"diff":"BookDiff:def037a745d87a16","output":"cancel","power":0.5}',
            ),
            (
                ofi.queue_add,
                "PassiveOFI:343db09c135e30a0",
                b'{"diff":"BookDiff:def037a745d87a16","output":"queue_add","power":0.5}',
            ),
            (
                ofi.queue_cancel,
                "PassiveOFI:93570a82c9377663",
                b'{"diff":"BookDiff:def037a745d87a16","output":"queue_cancel","power":0.5}',
            ),
            (
                ofi.reprice_add,
                "PassiveOFI:41fdace41ddf93e6",
                b'{"diff":"BookDiff:def037a745d87a16","output":"reprice_add","power":0.5}',
            ),
            (
                ofi.reprice_cancel,
                "PassiveOFI:883efd5d636edb5c",
                b'{"diff":"BookDiff:def037a745d87a16","output":"reprice_cancel","power":0.5}',
            ),
            (
                PassiveOFIImpulse(instrument),
                "PassiveOFIImpulse:a29c83d6b27c2e76",
                b'{"band_bps":15,"component":"net","instrument":"OKX.MONUSDT","passive_only":true,'
                b'"unit":"notional"}',
            ),
            (
                PassiveOFIImpulse(instrument, 12.0, "base", "queue_add", False, 3.0, 4, 2.0),
                "PassiveOFIImpulse:01600790fdfc48a1",
                b'{"band_bps":12,"component":"queue_add","decay_bps":3,"instrument":"OKX.MONUSDT",'
                b'"levels":4,"passive_only":false,"power":2,"unit":"base"}',
            ),
            (
                PassiveOFIImpulse(instrument=instrument, band_bps=15.0, component="add", power=1),
                "PassiveOFIImpulse:d04f234531b07635",
                b'{"band_bps":15,"component":"add","instrument":"OKX.MONUSDT","passive_only":true,'
                b'"unit":"notional"}',
            ),
            (
                PassiveOFIImpulse(
                    instrument, 1.5, "normalized", "cancel", decay_bps=2.5, power=0.5
                ),
                "PassiveOFIImpulse:7394c84f5378e0d9",
                b'{"band_bps":1.5,"component":"cancel","decay_bps":2.5,"instrument":"OKX.MONUSDT",'
                b'"passive_only":true,"power":0.5,"unit":"normalized"}',
            ),
            (
                PassiveOFIImpulse(instrument, component="reprice_add", levels=2),
                "PassiveOFIImpulse:088603055f68bfe2",
                b'{"band_bps":15,"component":"reprice_add","instrument":"OKX.MONUSDT","levels":2,'
                b'"passive_only":true,"unit":"notional"}',
            ),
            (
                PassiveOFIImpulse(instrument, component="reprice_cancel", levels=2, decay_bps=1),
                "PassiveOFIImpulse:25d9456601fd78c3",
                b'{"band_bps":15,"component":"reprice_cancel","decay_bps":1,'
                b'"instrument":"OKX.MONUSDT","levels":2,"passive_only":true,"unit":"notional"}',
            ),
            (
                PassiveOFIImpulse(instrument, component="queue_cancel", power=-0.0),
                "PassiveOFIImpulse:465fed2100b9ef47",
                b'{"band_bps":15,"component":"queue_cancel","instrument":"OKX.MONUSDT",'
                b'"passive_only":true,"power":0,"unit":"notional"}',
            ),
            (
                PassiveOFIImpulse(instrument, 0.0, levels=None, decay_bps=None),
                "PassiveOFIImpulse:7982963df1ec6bae",
                b'{"band_bps":0,"component":"net","instrument":"OKX.MONUSDT","passive_only":true,'
                b'"unit":"notional"}',
            ),
            (
                PassiveOFIImpulse(instrument, 15, levels=2, decay_bps=1),
                "PassiveOFIImpulse:57ea9d36e3cf30cf",
                b'{"band_bps":15,"component":"net","decay_bps":1,"instrument":"OKX.MONUSDT",'
                b'"levels":2,"passive_only":true,"unit":"notional"}',
            ),
            (
                PassiveOFIImpulse(instrument, 20, levels=2, decay_bps=1),
                "PassiveOFIImpulse:ae17837c026d49e2",
                b'{"band_bps":20,"component":"net","decay_bps":1,"instrument":"OKX.MONUSDT",'
                b'"levels":2,"passive_only":true,"unit":"notional"}',
            ),

            (Invalid(), "Invalid:44136fa355b3678a", b'{}'),
            (Now(), "Now:44136fa355b3678a", b'{}'),
            (Constant(2), "Constant:49c987621f206f09", b'{"value":2}'),
            (Constant(2.0), "Constant:fbc786c7adbdd061", b'{"value":2.0}'),
            (Constant(-0.0), "Constant:c848a4efa987f46b", b'{"value":-0.0}'),
            (Constant(0.0), "Constant:d8b42cb220d5fd59", b'{"value":0.0}'),
            (TimeClock(1), "TimeClock:1980eeb3d9637145", b'{"interval_seconds":1}'),
            (TimeClock(1.0), "TimeClock:139fa04eb3ef2c87", b'{"interval_seconds":1.0}'),
            (TimeClock(0.25), "TimeClock:a0178cf2560bd6a1", b'{"interval_seconds":0.25}'),
            (
                TimeLag(price, 1),
                "TimeLag:596e43ccdcdd0eb3",
                b'{"input":"Midpoint:9a12c891e6d911b0","lag_seconds":1.0}',
            ),
            (
                TimeLag(input=price, lag_seconds=5e-10),
                "TimeLag:04d69ceeb3a57170",
                b'{"input":"Midpoint:9a12c891e6d911b0","lag_seconds":5e-10}',
            ),
            (TimeToExpiry(1), "TimeToExpiry:d4ad9d987885b267", b'{"expiry_s":1}'),
            (
                TimeToExpiry(18_446_744_073, "seconds"),
                "TimeToExpiry:140e1eb32f6e0833",
                b'{"expiry_s":18446744073,"unit":"seconds"}',
            ),
            (
                TimeToExpiry(expiry_s=1, unit="years"),
                "TimeToExpiry:d4ad9d987885b267",
                b'{"expiry_s":1}',
            ),
            (
                ImpliedApy(price, 2_000_000_000),
                "ImpliedApy:2c91cb997cbfe724",
                b'{"expiry_s":2000000000,"input":"Midpoint:9a12c891e6d911b0"}',
            ),
            (
                ImpliedApy(price, 2_000_000_000, True),
                "ImpliedApy:1503ad872d0b8459",
                b'{"expiry_s":2000000000,"input":"Midpoint:9a12c891e6d911b0","is_yt_price":true}',
            ),
            (
                ImpliedApy(input=price, expiry_s=2_000_000_000, is_yt_price=False),
                "ImpliedApy:2c91cb997cbfe724",
                b'{"expiry_s":2000000000,"input":"Midpoint:9a12c891e6d911b0"}',
            ),
            (TimeClock(0), "TimeClock:467ec9442d322adb", b'{"interval_seconds":0}'),
            (Constant(True), "Constant:8c5aaab6e1efdec7", b'{"value":true}'),

            (
                Accumulator(price, clock),
                "Accumulator:cd8cb0df07a0289a",
                b'{"input_signal":"Midpoint:9a12c891e6d911b0","reset_signal":null,'
                b'"snap_signal":"TimeClock:1980eeb3d9637145"}',
            ),
            (
                Accumulator(price, clock, Now(), invalid_as_zero=False),
                "Accumulator:0d91b80e8aee66bc",
                b'{"input_signal":"Midpoint:9a12c891e6d911b0","invalid_as_zero":false,'
                b'"reset_signal":"Now:44136fa355b3678a",'
                b'"snap_signal":"TimeClock:1980eeb3d9637145"}',
            ),
            (
                Accumulator(
                    input_signal=price, snap_signal=clock, reset_signal=None, invalid_as_zero=True
                ),
                "Accumulator:cd8cb0df07a0289a",
                b'{"input_signal":"Midpoint:9a12c891e6d911b0","reset_signal":null,'
                b'"snap_signal":"TimeClock:1980eeb3d9637145"}',
            ),
            (
                Aggregate(price, "sum"),
                "Aggregate:8b958417da8f355f",
                b'{"input_signal":"Midpoint:9a12c891e6d911b0","mode":"sum","sample_signal":null,'
                b'"start_ns":null}',
            ),
            (
                Aggregate(price, "delta", clock, 42),
                "Aggregate:c99287c4f6bf183b",
                b'{"input_signal":"Midpoint:9a12c891e6d911b0","mode":"delta",'
                b'"sample_signal":"TimeClock:1980eeb3d9637145","start_ns":42}',
            ),
            (
                Aggregate(input_signal=price, mode="min", sample_signal=None, start_ns=0),
                "Aggregate:505dbce1cd942ce0",
                b'{"input_signal":"Midpoint:9a12c891e6d911b0","mode":"min","sample_signal":null,'
                b'"start_ns":0}',
            ),
            (
                Aggregate(price, "max", clock),
                "Aggregate:831fb2165cd513ce",
                b'{"input_signal":"Midpoint:9a12c891e6d911b0","mode":"max",'
                b'"sample_signal":"TimeClock:1980eeb3d9637145","start_ns":null}',
            ),
            (
                Aggregate(price, "mean", None, None),
                "Aggregate:2b04979d1f86b2eb",
                b'{"input_signal":"Midpoint:9a12c891e6d911b0","mode":"mean","sample_signal":null,'
                b'"start_ns":null}',
            ),
            (
                Aggregate(price, "first"),
                "Aggregate:7f926c2785556b31",
                b'{"input_signal":"Midpoint:9a12c891e6d911b0","mode":"first","sample_signal":null,'
                b'"start_ns":null}',
            ),
            (
                Aggregate(price, "last"),
                "Aggregate:cb7c2112e7c72b63",
                b'{"input_signal":"Midpoint:9a12c891e6d911b0","mode":"last","sample_signal":null,'
                b'"start_ns":null}',
            ),
            (
                Aggregate(price, "count"),
                "Aggregate:f425e4ef6ded586a",
                b'{"input_signal":"Midpoint:9a12c891e6d911b0","mode":"count","sample_signal":null,'
                b'"start_ns":null}',
            ),
            (
                Hold(price, clock),
                "Hold:37c7251e6d88984a",
                b'{"input_signal":"Midpoint:9a12c891e6d911b0",'
                b'"update_signal":"TimeClock:1980eeb3d9637145"}',
            ),
            (
                Hold(input_signal=price, update_signal=clock),
                "Hold:37c7251e6d88984a",
                b'{"input_signal":"Midpoint:9a12c891e6d911b0",'
                b'"update_signal":"TimeClock:1980eeb3d9637145"}',
            ),
            (
                PreviousPacket(price),
                "PreviousPacket:84b72b5908fc695a",
                b'{"input_signal":"Midpoint:9a12c891e6d911b0"}',
            ),
            (
                Cond(clock, price, Invalid()),
                "Cond:d5c708041df703e7",
                b'{"condition":"TimeClock:1980eeb3d9637145",'
                b'"signal_if_false":"Invalid:44136fa355b3678a",'
                b'"signal_if_true":"Midpoint:9a12c891e6d911b0"}',
            ),
            (
                Cond(condition=clock, signal_if_true=price, signal_if_false=Invalid()),
                "Cond:d5c708041df703e7",
                b'{"condition":"TimeClock:1980eeb3d9637145",'
                b'"signal_if_false":"Invalid:44136fa355b3678a",'
                b'"signal_if_true":"Midpoint:9a12c891e6d911b0"}',
            ),

            (
                EMA(price, clock, length),
                "EMA:a91a26d36e2a4afa",
                b'{"clock":"TimeClock:1980eeb3d9637145","input":"Midpoint:9a12c891e6d911b0",'
                b'"length":"Constant:a9c584f4ba45a809"}',
            ),
            (
                EMA(input=price, clock=clock, length=length),
                "EMA:a91a26d36e2a4afa",
                b'{"clock":"TimeClock:1980eeb3d9637145","input":"Midpoint:9a12c891e6d911b0",'
                b'"length":"Constant:a9c584f4ba45a809"}',
            ),
            (
                WeightedEMA(price, weight, clock, length),
                "WeightedEMA:43e27cb700987c40",
                b'{"clock":"TimeClock:1980eeb3d9637145","input":"Midpoint:9a12c891e6d911b0",'
                b'"length":"Constant:a9c584f4ba45a809","weight":"Constant:49c987621f206f09"}',
            ),
            (
                WeightedEMA(input=price, weight=weight, clock=clock, length=length),
                "WeightedEMA:43e27cb700987c40",
                b'{"clock":"TimeClock:1980eeb3d9637145","input":"Midpoint:9a12c891e6d911b0",'
                b'"length":"Constant:a9c584f4ba45a809","weight":"Constant:49c987621f206f09"}',
            ),
            (
                VolumeClockedEMA(price, weight, length),
                "VolumeClockedEMA:f7e1c816d6284022",
                b'{"half_life":"Constant:a9c584f4ba45a809","input":"Midpoint:9a12c891e6d911b0",'
                b'"weight":"Constant:49c987621f206f09"}',
            ),
            (
                VolumeClockedEMA(price, weight, length, True),
                "VolumeClockedEMA:876de81a6f040981",
                b'{"bias_corrected":true,"half_life":"Constant:a9c584f4ba45a809",'
                b'"input":"Midpoint:9a12c891e6d911b0","weight":"Constant:49c987621f206f09"}',
            ),
            (
                VolumeClockedEMA(
                    input=price, weight=weight, half_life=length, bias_corrected=False
                ),
                "VolumeClockedEMA:f7e1c816d6284022",
                b'{"half_life":"Constant:a9c584f4ba45a809","input":"Midpoint:9a12c891e6d911b0",'
                b'"weight":"Constant:49c987621f206f09"}',
            ),
            (
                BollingerBand(price, clock, length, weight, "middle"),
                "BollingerBand:2f96553ec837e265",
                b'{"clock":"TimeClock:1980eeb3d9637145","input":"Midpoint:9a12c891e6d911b0",'
                b'"length":"Constant:a9c584f4ba45a809","num_std":"Constant:49c987621f206f09",'
                b'"output":"middle"}',
            ),
            (
                BollingerBand(price, clock, length, weight, "upper"),
                "BollingerBand:bf834cd986bcddbb",
                b'{"clock":"TimeClock:1980eeb3d9637145","input":"Midpoint:9a12c891e6d911b0",'
                b'"length":"Constant:a9c584f4ba45a809","num_std":"Constant:49c987621f206f09",'
                b'"output":"upper"}',
            ),
            (
                BollingerBand(price, clock, length, weight, "lower"),
                "BollingerBand:d70b095a0b3049fe",
                b'{"clock":"TimeClock:1980eeb3d9637145","input":"Midpoint:9a12c891e6d911b0",'
                b'"length":"Constant:a9c584f4ba45a809","num_std":"Constant:49c987621f206f09",'
                b'"output":"lower"}',
            ),
            (
                BollingerBand(
                    input=price, clock=clock, length=length, num_std=weight, output="percent_b"
                ),
                "BollingerBand:a690f7c6ccd8ac6f",
                b'{"clock":"TimeClock:1980eeb3d9637145","input":"Midpoint:9a12c891e6d911b0",'
                b'"length":"Constant:a9c584f4ba45a809","num_std":"Constant:49c987621f206f09",'
                b'"output":"percent_b"}',
            ),
            (
                LinearCombination((1, 2, -0.0), (price, weight, price)),
                "LinearCombination:3fc0b530db1e6caa",
                b'{"signals":["Midpoint:9a12c891e6d911b0","Constant:49c987621f206f09",'
                b'"Midpoint:9a12c891e6d911b0"],"weights":[1,2,-0.0]}',
            ),
            (
                LinearCombination(weights=[1.0, 2, -0.0], signals=[price, weight, price]),
                "LinearCombination:92454d1f6e92660c",
                b'{"signals":["Midpoint:9a12c891e6d911b0","Constant:49c987621f206f09",'
                b'"Midpoint:9a12c891e6d911b0"],"weights":[1.0,2,-0.0]}',
            ),
            (
                TreeEnsemble([price], [TREE]),
                "TreeEnsemble:c1817340d1be434e",
                b'{"signals":["Midpoint:9a12c891e6d911b0"],'
                b'"trees":[{"default_left":[true,false,true],"left_children":[1,-1,-1],'
                b'"right_children":[2,-1,-1],"split_conditions":[0.123456789,0.0,3.0],'
                b'"split_indices":[0,-1,-1]}]}',
            ),
            (
                TreeEnsemble((price, weight), (leaf, TREE), 2, "logistic", True, clock),
                "TreeEnsemble:23d160d53198c9d8",
                b'{"allow_missing":true,"base_margin":2.0,"clock":"TimeClock:1980eeb3d9637145",'
                b'"link":"logistic","signals":["Midpoint:9a12c891e6d911b0",'
                b'"Constant:49c987621f206f09"],"trees":[{"default_left":[false],'
                b'"left_children":[-1],"right_children":[-1],"split_conditions":[-2.0],'
                b'"split_indices":[0]},{"default_left":[true,false,true],'
                b'"left_children":[1,-1,-1],"right_children":[2,-1,-1],'
                b'"split_conditions":[0.123456789,0.0,3.0],"split_indices":[0,-1,-1]}]}',
            ),
            (
                TreeEnsemble(
                    signals=[],
                    trees=[leaf],
                    base_margin=-0.0,
                    link="identity",
                    allow_missing=False,
                    clock=None,
                ),
                "TreeEnsemble:0be0ac8cd1273cdd",
                b'{"signals":[],"trees":[{"default_left":[false],"left_children":[-1],'
                b'"right_children":[-1],"split_conditions":[-2.0],"split_indices":[0]}]}',
            ),
            (
                TreeEnsemble([], [], link="exp"),
                "TreeEnsemble:3f492b5aa8d0102f",
                b'{"link":"exp","signals":[],"trees":[]}',
            ),
            (
                LinearCombination([True], [price]),
                "LinearCombination:9083c85f8ff75ac0",
                b'{"signals":["Midpoint:9a12c891e6d911b0"],"weights":[true]}',
            ),

            (
                Expression("s0 + s1", (price, weight)),
                "Expression:3314b3538454fff3",
                b'{"expression":"s0 + s1","signals":["Midpoint:9a12c891e6d911b0",'
                b'"Constant:49c987621f206f09"]}',
            ),
            (
                Expression(expression="s0+s1", signals=[price, weight]),
                "Expression:25a136fdb267d112",
                b'{"expression":"s0+s1","signals":["Midpoint:9a12c891e6d911b0",'
                b'"Constant:49c987621f206f09"]}',
            ),
            (
                Expression("s0+s1+s2", [price, weight, price]),
                "Expression:8c5b6fb5cf45ff09",
                b'{"expression":"s0+s1+s2","signals":["Midpoint:9a12c891e6d911b0",'
                b'"Constant:49c987621f206f09","Midpoint:9a12c891e6d911b0"]}',
            ),
            (
                price + weight,
                "Expression:25a136fdb267d112",
                b'{"expression":"s0+s1","signals":["Midpoint:9a12c891e6d911b0",'
                b'"Constant:49c987621f206f09"]}',
            ),
            (
                price + 2,
                "Expression:25a136fdb267d112",
                b'{"expression":"s0+s1","signals":["Midpoint:9a12c891e6d911b0",'
                b'"Constant:49c987621f206f09"]}',
            ),
            (
                price + 2.0,
                "Expression:9c55c39aace9f5da",
                b'{"expression":"s0+s1","signals":["Midpoint:9a12c891e6d911b0",'
                b'"Constant:fbc786c7adbdd061"]}',
            ),
            (
                2 + price,
                "Expression:07eb8d8166a312be",
                b'{"expression":"s0+s1","signals":["Constant:49c987621f206f09",'
                b'"Midpoint:9a12c891e6d911b0"]}',
            ),
            (
                price - 2.0,
                "Expression:4b0fe321e9d8bcb7",
                b'{"expression":"s0-s1","signals":["Midpoint:9a12c891e6d911b0",'
                b'"Constant:fbc786c7adbdd061"]}',
            ),
            (
                2.0 - price,
                "Expression:a9fc9f96217a5d11",
                b'{"expression":"s0-s1","signals":["Constant:fbc786c7adbdd061",'
                b'"Midpoint:9a12c891e6d911b0"]}',
            ),
            (
                price * 2,
                "Expression:65898b6e7cf2592d",
                b'{"expression":"s0*s1","signals":["Midpoint:9a12c891e6d911b0",'
                b'"Constant:49c987621f206f09"]}',
            ),
            (
                2 * price,
                "Expression:44117f2bedc7b7ab",
                b'{"expression":"s0*s1","signals":["Constant:49c987621f206f09",'
                b'"Midpoint:9a12c891e6d911b0"]}',
            ),
            (
                price / 2.0,
                "Expression:11bfcfe643957c08",
                b'{"expression":"s0/s1","signals":["Midpoint:9a12c891e6d911b0",'
                b'"Constant:fbc786c7adbdd061"]}',
            ),
            (
                2.0 / price,
                "Expression:4e64ea413182fe5b",
                b'{"expression":"s0/s1","signals":["Constant:fbc786c7adbdd061",'
                b'"Midpoint:9a12c891e6d911b0"]}',
            ),
            (
                price ** 2,
                "Expression:10faf2c34053e628",
                b'{"expression":"pow(s0,s1)","signals":["Midpoint:9a12c891e6d911b0",'
                b'"Constant:49c987621f206f09"]}',
            ),
            (
                2 ** price,
                "Expression:44f9b7599b053107",
                b'{"expression":"pow(s0,s1)","signals":["Constant:49c987621f206f09",'
                b'"Midpoint:9a12c891e6d911b0"]}',
            ),
            (
                -price,
                "Expression:9873ce94186358e8",
                b'{"expression":"-s0","signals":["Midpoint:9a12c891e6d911b0"]}',
            ),
            (
                abs(price),
                "Expression:6876348c4723a6cb",
                b'{"expression":"abs(s0)","signals":["Midpoint:9a12c891e6d911b0"]}',
            ),
            (
                price < 2,
                "Expression:d7b142d5e482942a",
                b'{"expression":"s0<s1","signals":["Midpoint:9a12c891e6d911b0",'
                b'"Constant:49c987621f206f09"]}',
            ),
            (
                price <= 2,
                "Expression:c02b281bcb8a476f",
                b'{"expression":"s0<=s1","signals":["Midpoint:9a12c891e6d911b0",'
                b'"Constant:49c987621f206f09"]}',
            ),
            (
                price > 2,
                "Expression:c47db9ce92afd404",
                b'{"expression":"s0>s1","signals":["Midpoint:9a12c891e6d911b0",'
                b'"Constant:49c987621f206f09"]}',
            ),
            (
                price >= 2,
                "Expression:6270a42bf243b876",
                b'{"expression":"s0>=s1","signals":["Midpoint:9a12c891e6d911b0",'
                b'"Constant:49c987621f206f09"]}',
            ),
            (
                2.0 < price,
                "Expression:689256b89813c019",
                b'{"expression":"s0>s1","signals":["Midpoint:9a12c891e6d911b0",'
                b'"Constant:fbc786c7adbdd061"]}',
            ),
            (
                2.0 <= price,
                "Expression:669dee37e6fb7a3f",
                b'{"expression":"s0>=s1","signals":["Midpoint:9a12c891e6d911b0",'
                b'"Constant:fbc786c7adbdd061"]}',
            ),
            (
                2.0 > price,
                "Expression:d04c74a2e0d20cc9",
                b'{"expression":"s0<s1","signals":["Midpoint:9a12c891e6d911b0",'
                b'"Constant:fbc786c7adbdd061"]}',
            ),
            (
                2.0 >= price,
                "Expression:b445cd4780dfd46d",
                b'{"expression":"s0<=s1","signals":["Midpoint:9a12c891e6d911b0",'
                b'"Constant:fbc786c7adbdd061"]}',
            ),

            (
                BlockchainAttr(instrument, "BlockNumber"),
                "BlockchainAttr:7e4c28f5057ae243",
                b'{"attr":"BlockNumber","instrument":"OKX.MONUSDT"}',
            ),
            (
                BlockchainAttr(instrument, "TransactionIndex"),
                "BlockchainAttr:6fe19e8c6cbffad7",
                b'{"attr":"TransactionIndex","instrument":"OKX.MONUSDT"}',
            ),
            (
                BlockchainAttr(instrument, "LogIndex"),
                "BlockchainAttr:6210f87f7e01d7d1",
                b'{"attr":"LogIndex","instrument":"OKX.MONUSDT"}',
            ),
            (
                BlockchainAttr(instrument=instrument, attr="TransactionHash"),
                "BlockchainAttr:22c188bbe1d366ce",
                b'{"attr":"TransactionHash","instrument":"OKX.MONUSDT"}',
            ),
            (
                CandleField(instrument, "open"),
                "CandleField:ff44ed2d11a70762",
                b'{"field":"open","instrument":"OKX.MONUSDT"}',
            ),
            (
                CandleField(instrument, "high"),
                "CandleField:e89eccce214c4e43",
                b'{"field":"high","instrument":"OKX.MONUSDT"}',
            ),
            (
                CandleField(instrument, "low"),
                "CandleField:e81b6c3152dd31cd",
                b'{"field":"low","instrument":"OKX.MONUSDT"}',
            ),
            (
                CandleField(instrument, "close"),
                "CandleField:25762bea05149ac6",
                b'{"field":"close","instrument":"OKX.MONUSDT"}',
            ),
            (
                CandleField(instrument=instrument, field="volume"),
                "CandleField:5781508d743a416c",
                b'{"field":"volume","instrument":"OKX.MONUSDT"}',
            ),
            (
                MarketDataCounter(instrument, "packets"),
                "MarketDataCounter:852e582851d5f9c1",
                b'{"instrument":"OKX.MONUSDT","mode":"packets"}',
            ),
            (
                MarketDataCounter(instrument=instrument, mode="updates"),
                "MarketDataCounter:7cf9110b194630f2",
                b'{"instrument":"OKX.MONUSDT","mode":"updates"}',
            ),
            (
                ExternalScalar(" OKX.MONUSDT ", " funding "),
                "ExternalScalar:e0d229c86b18c93e",
                b'{"instrument":" OKX.MONUSDT ","key":" funding "}',
            ),
            (
                ExternalScalar(instrument="KURU.MONUSDC", key="KURU.MONUSDC"),
                "ExternalScalar:54f6b74ca7558a1d",
                b'{"instrument":"KURU1.MONUSDC","key":"KURU.MONUSDC"}',
            ),
            (
                ExternalScalar(instrument, "Constant:0123456789abcdef"),
                "ExternalScalar:5c98cc3c8e662767",
                b'{"instrument":"OKX.MONUSDT","key":"Constant:0123456789abcdef"}',
            ),

            (
                TradeAttrImpulse(instrument, "side"),
                "TradeAttrImpulse:14867927053d328e",
                b'{"attr":"side","instrument":"OKX.MONUSDT"}',
            ),
            (
                TradeAttrImpulse(instrument, "price"),
                "TradeAttrImpulse:8a92fbf9f994f968",
                b'{"attr":"price","instrument":"OKX.MONUSDT"}',
            ),
            (
                TradeAttrImpulse(instrument, "quantity"),
                "TradeAttrImpulse:5653ea733c32ae61",
                b'{"attr":"quantity","instrument":"OKX.MONUSDT"}',
            ),
            (
                TradeAttrImpulse(instrument=instrument, attr="signed_quantity"),
                "TradeAttrImpulse:d99fb6b1f931bc91",
                b'{"attr":"signed_quantity","instrument":"OKX.MONUSDT"}',
            ),

            (
                TradePacketAccumulatorImpulse(instrument, "count"),
                "TradePacketAccumulatorImpulse:88fd118779be9a17",
                b'{"attr":"count","instrument":"OKX.MONUSDT"}',
            ),
            (
                TradePacketAccumulatorImpulse(instrument, "quantity"),
                "TradePacketAccumulatorImpulse:5653ea733c32ae61",
                b'{"attr":"quantity","instrument":"OKX.MONUSDT"}',
            ),
            (
                TradePacketAccumulatorImpulse(instrument, "signed_quantity"),
                "TradePacketAccumulatorImpulse:d99fb6b1f931bc91",
                b'{"attr":"signed_quantity","instrument":"OKX.MONUSDT"}',
            ),
            (
                TradePacketAccumulatorImpulse(instrument, "average_price"),
                "TradePacketAccumulatorImpulse:f606a1289c08fbf0",
                b'{"attr":"average_price","instrument":"OKX.MONUSDT"}',
            ),
            (
                TradePacketAccumulatorImpulse(instrument, "notional"),
                "TradePacketAccumulatorImpulse:4c4f83248edc5f4f",
                b'{"attr":"notional","instrument":"OKX.MONUSDT"}',
            ),
            (
                TradePacketAccumulatorImpulse(instrument, "buy_notional"),
                "TradePacketAccumulatorImpulse:1c5ae5455d6b7069",
                b'{"attr":"buy_notional","instrument":"OKX.MONUSDT"}',
            ),
            (
                TradePacketAccumulatorImpulse(instrument, "sell_notional"),
                "TradePacketAccumulatorImpulse:89f20cd4439b7b98",
                b'{"attr":"sell_notional","instrument":"OKX.MONUSDT"}',
            ),
            (
                TradePacketAccumulatorImpulse(instrument, "min_price"),
                "TradePacketAccumulatorImpulse:149960074bd2beb1",
                b'{"attr":"min_price","instrument":"OKX.MONUSDT"}',
            ),
            (
                TradePacketAccumulatorImpulse(instrument=instrument, attr="max_price"),
                "TradePacketAccumulatorImpulse:107de4a7c87fc252",
                b'{"attr":"max_price","instrument":"OKX.MONUSDT"}',
            ),

            (
                AggressorTradeImpulse(instrument, "count"),
                "AggressorTradeImpulse:88fd118779be9a17",
                b'{"attr":"count","instrument":"OKX.MONUSDT"}',
            ),
            (
                AggressorTradeImpulse(instrument, "quantity"),
                "AggressorTradeImpulse:5653ea733c32ae61",
                b'{"attr":"quantity","instrument":"OKX.MONUSDT"}',
            ),
            (
                AggressorTradeImpulse(instrument, "signed_quantity"),
                "AggressorTradeImpulse:d99fb6b1f931bc91",
                b'{"attr":"signed_quantity","instrument":"OKX.MONUSDT"}',
            ),
            (
                AggressorTradeImpulse(instrument, "average_price"),
                "AggressorTradeImpulse:f606a1289c08fbf0",
                b'{"attr":"average_price","instrument":"OKX.MONUSDT"}',
            ),
            (
                AggressorTradeImpulse(instrument, "notional"),
                "AggressorTradeImpulse:4c4f83248edc5f4f",
                b'{"attr":"notional","instrument":"OKX.MONUSDT"}',
            ),
            (
                AggressorTradeImpulse(instrument, "buy_notional"),
                "AggressorTradeImpulse:1c5ae5455d6b7069",
                b'{"attr":"buy_notional","instrument":"OKX.MONUSDT"}',
            ),
            (
                AggressorTradeImpulse(instrument, "sell_notional"),
                "AggressorTradeImpulse:89f20cd4439b7b98",
                b'{"attr":"sell_notional","instrument":"OKX.MONUSDT"}',
            ),
            (
                AggressorTradeImpulse(instrument, "min_price"),
                "AggressorTradeImpulse:149960074bd2beb1",
                b'{"attr":"min_price","instrument":"OKX.MONUSDT"}',
            ),
            (
                AggressorTradeImpulse(instrument, "max_price"),
                "AggressorTradeImpulse:107de4a7c87fc252",
                b'{"attr":"max_price","instrument":"OKX.MONUSDT"}',
            ),
            (
                AggressorTradeImpulse(instrument, "side"),
                "AggressorTradeImpulse:14867927053d328e",
                b'{"attr":"side","instrument":"OKX.MONUSDT"}',
            ),
            (
                AggressorTradeImpulse(instrument=instrument, attr="aggressor_key"),
                "AggressorTradeImpulse:d47fc16b1828428e",
                b'{"attr":"aggressor_key","instrument":"OKX.MONUSDT"}',
            ),

            (
                TradeImpactImpulse(instrument),
                "TradeImpactImpulse:0c043c752476136d",
                b'{"instrument":"OKX.MONUSDT","metric":"signed_power_notional","power":0.5}',
            ),
            (
                TradeImpactImpulse(instrument, "impact_bps", 2),
                "TradeImpactImpulse:4c200e7deeeb9637",
                b'{"instrument":"OKX.MONUSDT","metric":"impact_bps","power":2.0}',
            ),
            (
                TradeImpactImpulse(
                    instrument=instrument, metric="signed_power_notional", power=-0.0
                ),
                "TradeImpactImpulse:01d96a4ad42241fe",
                b'{"instrument":"OKX.MONUSDT","metric":"signed_power_notional","power":-0.0}',
            ),
            (
                TradeImpactImpulse(instrument, power=0),
                "TradeImpactImpulse:7e0261b96a44488c",
                b'{"instrument":"OKX.MONUSDT","metric":"signed_power_notional","power":0.0}',
            ),

            (
                get_midpoint_signal(instrument)[0].get_signal(),
                "Midpoint:9a12c891e6d911b0",
                b'{"instrument":"OKX.MONUSDT"}',
            ),
            (
                get_pfn_signals(instrument)[0].get_signal(),
                "PriceForNotional:9728cdb5c9438972",
                b'{"instrument":"OKX.MONUSDT","invalid_if_out_of_size":false,"max_depth_bps":25,'
                b'"metric":"mean","target_notional":100}',
            ),
            (
                get_pfn_signals(instrument, [100.0], None)[0].get_signal(),
                "PriceForNotional:12881ab7ef73cd62",
                b'{"instrument":"OKX.MONUSDT","invalid_if_out_of_size":false,"metric":"mean",'
                b'"target_notional":100.0}',
            ),
            (
                get_pfs_signals(instrument)[0].get_signal(),
                "PriceForSize:3d3ae3ca14008a7e",
                b'{"instrument":"OKX.MONUSDT","invalid_if_out_of_size":false,"max_depth_bps":25,'
                b'"metric":"mean","target_qty":100}',
            ),
            (
                get_pfs_signals(instrument, [10.0], "ask", None)[0].get_signal(),
                "PriceForSize:5745568f637886f9",
                b'{"instrument":"OKX.MONUSDT","invalid_if_out_of_size":false,"metric":"ask",'
                b'"target_qty":10.0}',
            ),
            (
                get_pfrq_signals(instrument, 12)[0].get_signal(),
                "PriceForRestingQuantity:cc334f353a0baec6",
                b'{"instrument":"OKX.MONUSDT","levels":1,"max_depth_bps":12,"metric":"mean"}',
            ),
            (
                get_pfrq_signals(instrument, 12.0, 2, "bid", 4)[1].get_signal(),
                "PriceForRestingQuantity:200188f070dbba26",
                b'{"instrument":"OKX.MONUSDT","levels":2,"max_depth_bps":12.0,"max_size":4,'
                b'"metric":"bid"}',
            ),
            (
                get_relative_price_signals_static_ratio(
                    instrument, "KURU.MONUSDC", [1], [2], [3]
                )[0].get_signal(),
                "Expression:e4a38ca0166d9e6d",
                b'{"expression":"s0 + s1 * (s2 - s3)","signals":["EMA:5751ec8aa6307a23",'
                b'"Constant:48208f9428d64634","PriceForNotional:aad97be6669ecfb7",'
                b'"EMA:106b046a9ce87557"]}',
            ),
            (
                get_relative_price_signals_auto_ratio(
                    instrument, "KURU.MONUSDC", [1], [2], [3]
                )[0].get_signal(),
                "Expression:7cd02475c7354197",
                b'{"expression":"s0 + s1 * (s2 - s3)","signals":["EMA:5751ec8aa6307a23",'
                b'"Hold:d6b6b9a122caa205","PriceForNotional:aad97be6669ecfb7",'
                b'"EMA:106b046a9ce87557"]}',
            ),
            (
                get_event_weighted_ema_trade_price_signals(instrument)[0].get_signal(),
                "WeightedEMA:4a1f2026abee1d5b",
                b'{"clock":"Expression:a8bb9c7689f72e48",'
                b'"input":"TradeAttrImpulse:8a92fbf9f994f968",'
                b'"length":"Constant:36060134d807a85b",'
                b'"weight":"TradeAttrImpulse:5653ea733c32ae61"}',
            ),
            (
                get_volume_clocked_ema_trade_price_signals(instrument)[0].get_signal(),
                "VolumeClockedEMA:e47e782b438fca18",
                b'{"half_life":"Constant:a97b993a82f175fa",'
                b'"input":"TradeAttrImpulse:8a92fbf9f994f968",'
                b'"weight":"TradeAttrImpulse:5653ea733c32ae61"}',
            ),
            (
                get_trade_flow_imbalance_signals(instrument)[0].get_signal(),
                "VolumeClockedEMA:0658b2927deb1867",
                b'{"bias_corrected":true,"half_life":"Constant:a97b993a82f175fa",'
                b'"input":"TradeAttrImpulse:14867927053d328e",'
                b'"weight":"TradeAttrImpulse:5653ea733c32ae61"}',
            ),
            (
                get_trade_flow_imbalance_signals(instrument, [1000.0])[0].get_signal(),
                "VolumeClockedEMA:b6465f07d9e5ce8c",
                b'{"bias_corrected":true,"half_life":"Constant:2707223ef5e48d98",'
                b'"input":"TradeAttrImpulse:14867927053d328e",'
                b'"weight":"TradeAttrImpulse:5653ea733c32ae61"}',
            ),
        )
        for index, (signal, expected_id, expected_params) in enumerate(cases):
            with self.subTest(index=index, signal=expected_id):
                self.assertEqual(signal.id, expected_id)
                spec = signal.to_json()
                self.assertEqual(tuple(spec)[:2], ("id", "type"))
                self.assertEqual(spec.pop("id"), expected_id)
                self.assertEqual(spec.pop("type"), expected_id.partition(":")[0])
                params = json.dumps(spec, sort_keys=True, separators=(",", ":")).encode()
                self.assertEqual(params, expected_params)

    def test_rejected_params(self) -> None:
        instrument = "OKX.MONUSDT"
        price = Midpoint(instrument)
        clock = TimeClock(1)
        diff = BookDiff(instrument)
        cases = (
            lambda: BookField(instrument, "Bid", "price"),
            lambda: BookField(instrument, "ask", "size"),
            lambda: BookField(instrument, "bid", "quantity", -1),
            lambda: BookField(instrument, "ask", "near_price", 0, True),
            lambda: BookField(instrument, "bid", "far_price", 0, True),
            lambda: PriceForSize(instrument, 1, "mid"),
            lambda: PriceForSize(instrument, 1, invalid_if_out_of_size=0),
            lambda: PriceForSize(instrument, 1, max_depth_bps=-1),
            lambda: PriceForNotional(instrument, 1, "mid"),
            lambda: PriceForNotional(instrument, 1, invalid_if_out_of_size=1),
            lambda: PriceForNotional(instrument, 1, max_depth_bps=False),
            lambda: PriceForRestingQuantity(instrument, -1),
            lambda: PriceForRestingQuantity(instrument, True),
            lambda: PriceForRestingQuantity(instrument, 1, "mid"),
            lambda: PriceForRestingQuantity(instrument, 1, levels=0),
            lambda: PriceForRestingQuantity(instrument, 1, levels=1.0),
            lambda: PriceForRestingQuantity(instrument, 1, max_size=0),
            lambda: PriceForRestingQuantity(instrument, 1, max_size=True),
            lambda: BookDiff(instrument, -1),
            lambda: BookDiff(instrument, unit="quote"),
            lambda: BookDiff(instrument, passive_only=1),
            lambda: BookDiff(instrument, decay_bps=0),
            lambda: BookDiff(instrument, decay_bps=True),
            lambda: BookDiff(instrument, levels=0),
            lambda: BookDiff(instrument, levels=1.0),
            lambda: PassiveOFI(price),
            lambda: PassiveOFI(diff, power=True),
            lambda: PassiveOFI(diff, output="Net"),
            lambda: PassiveOFIImpulse(instrument, power=-1),
            lambda: PassiveOFIImpulse(instrument, component="total"),
            lambda: PassiveOFIImpulse(instrument, levels=True),
            lambda: TimeLag(1, 1),
            lambda: TimeLag(price, True),
            lambda: TimeLag(price, 4.9e-10),
            lambda: TimeLag(price, 2**64 / 1e9),
            lambda: TimeToExpiry(0),
            lambda: TimeToExpiry(18_446_744_074),
            lambda: TimeToExpiry(1.0),
            lambda: TimeToExpiry(1, None),
            lambda: ImpliedApy(price, True),
            lambda: ImpliedApy(price, 1, is_yt_price=1),
            lambda: Accumulator(price, clock, 0),
            lambda: Accumulator(price, clock, None, False),
            lambda: Accumulator(price, clock, invalid_as_zero=1),
            lambda: Aggregate(price, "avg"),
            lambda: Aggregate(price, "sum", 1),
            lambda: Aggregate(price, "sum", start_ns=-1),
            lambda: Aggregate(price, "sum", start_ns=False),
            lambda: Aggregate(price, "sum", start_ns=1.0),
            lambda: EMA(price, clock, 5),
            lambda: VolumeClockedEMA(price, price, clock, bias_corrected=1),
            lambda: BollingerBand(price, clock, price, clock),
            lambda: BollingerBand(price, clock, price, clock, "mean"),
            lambda: LinearCombination([1], [price, clock]),
            lambda: Expression("s0", {"s0": price}),
            lambda: Expression("s0", [1]),
            lambda: diff + price,
            lambda: price + diff,
            lambda: price + True,
            lambda: False + price,
            lambda: pow(price, 2, 3),
            lambda: TreeEnsemble([], [], base_margin=True),
            lambda: TreeEnsemble([], [], base_margin=float("nan")),
            lambda: TreeEnsemble([], [], link="log"),
            lambda: TreeEnsemble([], [], allow_missing=1),
            lambda: TreeEnsemble([], [], clock=0),
            lambda: TreeEnsemble([], [{}]),
            lambda: TreeEnsemble([], [TREE]),
            lambda: TreeEnsemble([price], [dict(TREE, default_left=[1, 2, 0])]),
            lambda: TreeEnsemble([price], [dict(TREE, split_indices=[True, 0, 0])]),
            lambda: TreeEnsemble([price], [dict(TREE, split_conditions=[1e39, 0, 0])]),
            lambda: TreeEnsemble([price], [dict(TREE, split_conditions=[True, 0, 0])]),
            lambda: TreeEnsemble([price], [dict(TREE, left_children=[1, -1])]),
            lambda: TreeEnsemble([price], [dict(TREE, left_children=[3, -1, -1])]),
            lambda: TreeEnsemble([price], [dict(TREE, left_children=[0, -1, -1])]),
            lambda: BlockchainAttr(instrument, "blocknumber"),
            lambda: CandleField(instrument, "Close"),
            lambda: MarketDataCounter(instrument, "packet"),
            lambda: ExternalScalar(" ", "key"),
            lambda: ExternalScalar(instrument, " "),
            lambda: ExternalScalar(instrument, 1),
            lambda: TradeAttrImpulse(instrument, "count"),
            lambda: TradePacketAccumulatorImpulse(instrument, "side"),
            lambda: AggressorTradeImpulse(instrument, "price"),
            lambda: TradeImpactImpulse(instrument, "notional"),
            lambda: TradeImpactImpulse(instrument, power=True),
            lambda: TradeImpactImpulse(instrument, power=-1),
            lambda: TradeImpactImpulse(instrument, power=float("inf")),
        )
        for construct in cases:
            with self.subTest(line=construct.__code__.co_firstlineno):
                self.assertRaises((TypeError, ValueError), construct)
