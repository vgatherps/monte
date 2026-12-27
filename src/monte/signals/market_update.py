from __future__ import annotations

from dataclasses import dataclass
from typing import Literal, overload

from . import _params
from .generated import Candle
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


def CandleField(instrument: str, field: str) -> Number:
    """Read one field of a completed candle."""
    if field not in Candle._outputs:
        raise ValueError(f"unsupported candle field {field!r}")
    return getattr(Candle(instrument), field)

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


__all__ = [
    "BlockchainAttr",
    "MarketDataCounter",
]
