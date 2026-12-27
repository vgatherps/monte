from __future__ import annotations

from dataclasses import dataclass
from typing import Literal, overload

from . import _params
from .signal import Number, Text


@overload
def BlockchainAttr(instrument: str, attr: Literal["TransactionHash"]) -> Text: ...


@overload
def BlockchainAttr(
    instrument: str, attr: Literal["BlockNumber", "TransactionIndex", "LogIndex"]
) -> Number: ...


def BlockchainAttr(instrument: str, attr: str) -> Number | Text:
    """Market-update signal exposing blockchain metadata for one instrument."""
    _params.string("attr", attr, ("BlockNumber", "TransactionIndex", "LogIndex", "TransactionHash"))
    kind = Text if attr == "TransactionHash" else Number
    return kind("BlockchainAttr", {"instrument": _params.string("instrument", instrument), "attr": attr})


@dataclass(frozen=True)
class CandleField(Number):
    """A field of the latest completed candle in historical candle replay."""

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


@dataclass(frozen=True)
class MarketDataCounter(Number):
    """Signal counting packets or updates observed for one instrument."""

    def __init__(self, instrument: str, mode: str) -> None:
        if mode not in {"packets", "updates"}:
            raise ValueError("mode must be 'packets' or 'updates'")
        super().__init__(
            name="MarketDataCounter",
            params={"instrument": instrument, "mode": mode},
        )

    @property
    def instrument(self) -> str:
        return str(self.params["instrument"])

    @property
    def mode(self) -> str:
        return str(self.params["mode"])


@dataclass(frozen=True)
class ExternalScalar(Number):
    """Signal reading a keyed numeric scalar from an instrument's market-data feed."""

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


__all__ = [
    "BlockchainAttr",
    "ExternalScalar",
    "CandleField",
    "MarketDataCounter",
]
