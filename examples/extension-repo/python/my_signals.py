"""Example Python wrapper for a private Signal defined outside `monte`."""

from __future__ import annotations

from dataclasses import dataclass

from monte.signals import Signal, register_signal_type


@register_signal_type
@dataclass(frozen=True)
class SpreadBps(Signal):
    """Top-of-book spread in basis points for `instrument`."""
    _inputs = ()

    def __init__(self, instrument: str) -> None:
        super().__init__(
            name="SpreadBps",
            params={"instrument": instrument},
        )
