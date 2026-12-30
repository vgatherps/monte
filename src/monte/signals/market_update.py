from __future__ import annotations

from dataclasses import dataclass
from typing import Literal, overload

from .generated import Blockchain, MarketDataCounts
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


@dataclass(frozen=True, eq=False)
class CandleField(Number):
    """A field of the latest completed candle in historical candle replay."""
    _inputs = ()

    def __init__(self, instrument: str, field: str) -> None:
        if field not in {"open", "high", "low", "close", "volume"}:
            raise ValueError(f"unsupported candle field {field!r}")
        super().__init__(name="CandleField", params={"instrument": instrument, "field": field})

    @property
    def instrument(self) -> str:
        return str(self.params["instrument"])

    @property
    def field(self) -> str:
        return str(self.params["field"])

    def _readable_str(self) -> str:
        return f"CandleField({self.instrument}, {self.field})"


def MarketDataCounter(instrument: str, mode: str) -> Integer:
    """Read the cumulative packet or update count for one instrument."""
    if mode not in MarketDataCounts._outputs:
        raise ValueError("mode must be 'packets' or 'updates'")
    return getattr(MarketDataCounts(instrument), mode)


@dataclass(frozen=True, eq=False)
class ExternalScalar(Number):
    """Signal reading a keyed numeric scalar from an instrument's market-data feed."""
    _inputs = ()

    def __init__(self, instrument: str, key: str) -> None:
        if not isinstance(instrument, str) or not instrument.strip():
            raise ValueError("instrument must be a non-empty string")
        if not isinstance(key, str) or not key.strip():
            raise ValueError("key must be a non-empty string")
        super().__init__(
            name="ExternalScalar",
            params={"instrument": instrument, "key": key},
        )

    @property
    def instrument(self) -> str:
        return str(self.params["instrument"])

    @property
    def key(self) -> str:
        return str(self.params["key"])

    def _readable_str(self) -> str:
        return f"ExternalScalar({self.instrument}, {self.key})"

    @property
    def required_instruments(self) -> set[str]:
        return {self.instrument}


__all__ = [
    "BlockchainAttr",
    "ExternalScalar",
    "CandleField",
    "MarketDataCounter",
]
