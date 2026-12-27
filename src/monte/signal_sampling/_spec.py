from __future__ import annotations

from collections.abc import Mapping, Sequence
from typing import Any

from monte.signals import Signal, registered_signal_types
from monte.signals.signal import require
from monte._hashing import canonical_json_digest

JsonObject = dict[str, Any]


def require_reference(field: str, value: Any, expected: type | tuple[type, ...]) -> None:
    if isinstance(value, Mapping):
        name = value.get("type") or str(value.get("id", "")).partition(":")[0]
    elif isinstance(value, str):
        name = value.partition(":")[0]
    else:
        require(field, value, expected)
        return
    constructor = registered_signal_types().get(name)
    if isinstance(constructor, type) and constructor._outputs:
        reference = value if isinstance(value, str) else str(value.get("id", ""))
        output = reference.partition(".")[2]
        if output not in constructor._outputs:
            raise TypeError(f"{field} needs one output of {name}: {', '.join(constructor._outputs)}")
        constructor = constructor._outputs[output]
    if isinstance(constructor, type) and not issubclass(constructor, expected):
        raise TypeError(f"{field} cannot use {name}")


def json_value(value: Any, *, signal_refs: bool = False) -> Any:
    if isinstance(value, Signal):
        return value.id if signal_refs else value.to_json()
    if hasattr(value, "to_json"):
        return value.to_json()
    if isinstance(value, Mapping):
        return {
            str(key): json_value(item, signal_refs=signal_refs)
            for key, item in value.items()
        }
    if isinstance(value, Sequence) and not isinstance(value, str | bytes | bytearray):
        return [json_value(item, signal_refs=signal_refs) for item in value]
    return value


def find_instruments(value: Any) -> set[str]:
    instruments: set[str] = set()
    required_instruments = getattr(value, "required_instruments", None)
    if required_instruments is not None:
        return set(required_instruments)
    if isinstance(value, Mapping):
        fields = ()
        if isinstance(name := value.get("type"), str):
            fields = getattr(registered_signal_types().get(name), "_instrument_fields", ())
        for field in ("instrument", *fields):
            if isinstance(instrument := value.get(field), str):
                instruments.add(instrument)
        for item in value.values():
            instruments.update(find_instruments(item))
    elif isinstance(value, Sequence) and not isinstance(value, str | bytes | bytearray):
        for item in value:
            instruments.update(find_instruments(item))
    return instruments


def sampler_id(sampler_type: str, params: Mapping[str, Any]) -> str:
    identity = {"type": sampler_type, **json_value(params, signal_refs=True)}
    digest = canonical_json_digest(identity, 16)
    return f"{sampler_type}:{digest}"


def lookahead_id(lookahead_type: str, params: Mapping[str, Any]) -> str:
    identity = {"type": lookahead_type, **json_value(params, signal_refs=True)}
    digest = canonical_json_digest(identity, 16)
    return f"{lookahead_type}:{digest}"

