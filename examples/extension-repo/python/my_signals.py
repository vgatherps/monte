"""Example Python wrapper for a private Signal defined outside `monte`."""

from __future__ import annotations

from dataclasses import dataclass

from monte.signals import Number, register_signal_type


@register_signal_type
@dataclass(frozen=True)
class SpreadBps(Number):
    """Top-of-book spread in basis points for `instrument`."""

    def __init__(self, instrument: str) -> None:
        super().__init__(
            name="SpreadBps",
            params={"instrument": instrument},
        )
