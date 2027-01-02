"""Signal specification builders grouped by market-data domain."""

from .book import (
    BookActivityImpulse,
    BookField,
    PassiveOFIImpulse,
)
from .market_update import BlockchainAttr, CandleField, MarketDataCounter
from .generated import *  # noqa: F403
from .generated import __all__ as _generated_names
from .component import (
    Aggregate,
    BollingerBand,
    EWCovariance,
    LinearCombination as LinearCombination,
    RealizedApy as RealizedApy,
    RollingRank,
    TreeEnsemble as TreeEnsemble,
)
from .serde import (
    SIGNAL_MODULES_ENV,
    deserialize_signal,
    deserialize_signal_closure,
    register_signal_type,
    registered_signal_types,
    unregister_signal_type,
)
from .signal import Column, Integer, JsonObject, Number, NumberInput, Numeric, Signal, Text
from .trade import AggressorTradeImpulse, TradeAttrImpulse, TradeImpactImpulse, TradePacketAccumulatorImpulse

__all__ = [
    *_generated_names,
    "Aggregate",
    "AggressorTradeImpulse",
    "BlockchainAttr",
    "BollingerBand",
    "BookActivityImpulse",
    "BookField",
    "CandleField",
    "Column",
    "EWCovariance",
    "Integer",
    "JsonObject",
    "MarketDataCounter",
    "Number",
    "NumberInput",
    "Numeric",
    "PassiveOFIImpulse",
    "RollingRank",
    "SIGNAL_MODULES_ENV",
    "Signal",
    "Text",
    "TradeAttrImpulse",
    "TradeImpactImpulse",
    "TradePacketAccumulatorImpulse",
    "deserialize_signal",
    "deserialize_signal_closure",
    "register_signal_type",
    "registered_signal_types",
    "unregister_signal_type",
]
