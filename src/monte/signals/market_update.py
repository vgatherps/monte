from __future__ import annotations

from typing import Literal, overload

from .generated import Blockchain, Candle, MarketDataCounts
from .signal import Integer, Number, Text


@overload
def BlockchainAttr(instrument: str, attr: Literal["TransactionHash"]) -> Text: ...


@overload
def BlockchainAttr(
    instrument: str, attr: Literal["BlockNumber", "TransactionIndex", "LogIndex"]
) -> Integer: ...


def BlockchainAttr(instrument: str, attr: str) -> Integer | Text:
    """Market-update signal exposing blockchain metadata for one instrument."""
    chain = Blockchain(instrument)
    match attr:
        case "BlockNumber": return chain.block_number
        case "TransactionIndex": return chain.transaction_index
        case "LogIndex": return chain.log_index
        case "TransactionHash": return chain.transaction_hash
        case _: raise ValueError(f"unsupported blockchain attr {attr!r}")


def CandleField(instrument: str, field: str) -> Number:
    """Read one field of a completed candle."""
    if field not in Candle._outputs:
        raise ValueError(f"unsupported candle field {field!r}")
    return getattr(Candle(instrument), field)


def MarketDataCounter(instrument: str, mode: str) -> Integer:
    """Read the cumulative packet or update count for one instrument."""
    if mode not in MarketDataCounts._outputs:
        raise ValueError("mode must be 'packets' or 'updates'")
    return getattr(MarketDataCounts(instrument), mode)
