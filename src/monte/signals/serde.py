from __future__ import annotations

from collections.abc import Mapping, Sequence
import importlib
import os
import re
from types import UnionType
from typing import Any, Callable, TypeVar, overload

from . import book, component, generated, market_update, rates, trade
from .signal import JsonObject, Signal, require
from monte._hashing import canonical_json_digest

SIGNAL_ID_RE = re.compile(r"^[A-Za-z][A-Za-z0-9_]*:[0-9a-f]{16}$")
SIGNAL_MODULES_ENV = "MONTE_SIGNAL_MODULES"
_BUILTINS: dict[str, type[Signal]] = {
    name: getattr(component, name, getattr(generated, name)) for name in generated._SIGNALS
}
_BUILTINS.update({
    "Accumulator": component.Accumulator,
    "Aggregate": component.Aggregate,
    "Hold": component.Hold,
    "PreviousPacket": component.PreviousPacket,
    "Constant": component.Constant,
    "Invalid": component.Invalid,
    "TimeClock": component.TimeClock,
    "Now": component.Now,
    "Cond": component.Cond,
    "Expression": component.Expression,
    "EMA": component.EMA,
    "WeightedEMA": component.WeightedEMA,
    "EWCovariance": component.EWCovariance,
    "RollingRank": component.RollingRank,
    "BollingerBand": component.BollingerBand,
    "VolumeClockedEMA": component.VolumeClockedEMA,
    "LinearCombination": component.LinearCombination,
    "TreeEnsemble": component.TreeEnsemble,
    "TimeLag": component.TimeLag,
    "TimeToExpiry": rates.TimeToExpiry,
    "ImpliedApy": rates.ImpliedApy,
    "RealizedApy": rates.RealizedApy,
    "BlockchainAttr": market_update.BlockchainAttr,
    "CandleField": market_update.CandleField,
    "MarketDataCounter": market_update.MarketDataCounter,
    "ExternalScalar": market_update.ExternalScalar,
    "TradeAttrImpulse": trade.TradeAttrImpulse,
    "TradePacketAccumulatorImpulse": trade.TradePacketAccumulatorImpulse,
    "AggressorTradeImpulse": trade.AggressorTradeImpulse,
    "TradeImpactImpulse": trade.TradeImpactImpulse,
    "Midpoint": book.Midpoint,
    "Microprice": book.Microprice,
    "BookField": book.BookField,
    "PriceForSize": book.PriceForSize,
    "PriceForNotional": book.PriceForNotional,
    "PriceForRestingQuantity": book.PriceForRestingQuantity,
    "BookActivityImpulse": book.BookActivityImpulse,
    "PassiveOFIImpulse": book.PassiveOFIImpulse,
})
_CUSTOM_SIGNAL_TYPES: dict[str, type[Signal]] = {}
_IMPORTED_SIGNAL_MODULES: set[str] = set()
_SignalT = TypeVar("_SignalT", bound=Signal)


def require_reference(field: str, value: Any, expected: type | UnionType) -> None:
    if not isinstance(value, str | Mapping):
        require(field, value, expected)
        return

    name = value.get("type") if isinstance(value, Mapping) else None
    output = None
    if isinstance(value, str) or "id" in value:
        reference = value if isinstance(value, str) else value["id"]
        if not isinstance(reference, str):
            raise ValueError(f"{field} needs a string signal id")
        node, dot, output = reference.partition(".")
        match = re.fullmatch(r"([A-Za-z0-9_]+):[A-Za-z0-9_-]+", node)
        if not match or (dot and not output.isidentifier()):
            raise ValueError(f"{field} needs a signal id of the form SignalName:identifier[.output]")
        if name is not None and name != match[1]:
            raise ValueError(f"{field} signal id {node} does not match type {name}")
        name = match[1]
    elif not isinstance(name, str) or not name.strip():
        raise ValueError(f"{field} needs a signal type or id")

    _import_env_signal_modules()
    constructor = _BUILTINS.get(name) or _CUSTOM_SIGNAL_TYPES.get(name)
    if isinstance(constructor, type) and constructor._outputs:
        if output not in constructor._outputs:
            raise TypeError(f"{field} needs one output of {name}: {', '.join(constructor._outputs)}")
        constructor = constructor._outputs[output]
    elif isinstance(constructor, type) and output:
        raise ValueError(f"{field}: {name} has one output; use its id without .{output}")
    if isinstance(constructor, type) and not issubclass(constructor, expected):
        raise TypeError(f"{field} cannot use {name}")


def deserialize_signal_closure(
    signal_specs: Sequence[Mapping[str, Any]],
) -> dict[str, Signal]:
    """Deserialize a complete signal closure into Python Signal objects by id."""
    specs = _normalize_signal_specs(signal_specs)
    specs_by_id = {str(spec["id"]): spec for spec in specs}
    signals: dict[str, Signal] = {}
    visiting: list[str] = []

    def build(signal_id: str) -> Signal:
        if signal_id in signals:
            return signals[signal_id]
        if signal_id in visiting:
            cycle = " -> ".join([*visiting, signal_id])
            raise ValueError(f"signal dependency cycle: {cycle}")

        spec = specs_by_id.get(signal_id)
        if spec is None:
            raise ValueError(f"missing signal spec for {signal_id}")

        visiting.append(signal_id)
        try:
            type_name = str(spec["type"])
            params = {
                key: _resolve_signal_refs(value, build)
                for key, value in spec.items()
                if key not in {"id", "type"}
            }
            signal = _construct_signal(type_name, params)
        finally:
            visiting.pop()

        if signal.id != signal_id and not _stored_id_matches(spec, signal_id):
            raise ValueError(
                f"deserialized {type_name} id mismatch: expected {signal_id}, got {signal.id}"
            )
        signals[signal_id] = signal
        return signal

    for spec in specs:
        build(str(spec["id"]))
    return signals


def _stored_id_matches(spec: Mapping[str, Any], signal_id: str) -> bool:
    """Whether `signal_id` is the ID of `spec`'s params exactly as stored.

    A file saved before a venue rename (`KURU.MONUSDC`, now `KURU1.MONUSDC`)
    keeps the IDs of its old names. Its Signals load under the current name,
    which gives them new IDs, so the stored ID is checked against the params
    as written instead.
    """
    params = {key: value for key, value in spec.items() if key not in {"id", "type"}}
    digest = canonical_json_digest(params, 16)
    return signal_id == f"{spec['type']}:{digest}"


def deserialize_signal(
    signal_id: str,
    signal_specs: Sequence[Mapping[str, Any]],
) -> Signal:
    """Deserialize one signal from a complete signal closure."""
    signals = deserialize_signal_closure(signal_specs)
    try:
        return signals[signal_id]
    except KeyError as exc:
        raise ValueError(f"missing signal spec for {signal_id}") from exc


def _normalize_signal_specs(signal_specs: Sequence[Mapping[str, Any]]) -> list[JsonObject]:
    normalized: dict[str, JsonObject] = {}
    for signal in signal_specs:
        if not isinstance(signal, Mapping):
            raise ValueError("each signal spec must be an object")
        payload = dict(signal)
        signal_id = payload.get("id")
        type_name = payload.get("type")
        if not isinstance(signal_id, str) or not isinstance(type_name, str):
            raise ValueError(f"signal spec must contain string id and type: {payload}")
        previous = normalized.get(signal_id)
        if previous is not None and previous != payload:
            raise ValueError(f"duplicate signal id with different specs: {signal_id}")
        normalized[signal_id] = payload
    return list(normalized.values())


def _resolve_signal_refs(value: Any, build: Callable[[str], Signal]) -> Any:
    if isinstance(value, str):
        if SIGNAL_ID_RE.fullmatch(value):
            return build(value)
        return value
    if isinstance(value, Mapping):
        return {str(key): _resolve_signal_refs(item, build) for key, item in value.items()}
    if isinstance(value, Sequence) and not isinstance(value, str | bytes | bytearray):
        return [_resolve_signal_refs(item, build) for item in value]
    return value


@overload
def register_signal_type(
    signal_type: type[_SignalT],
    *,
    type_name: str | None = None,
) -> type[_SignalT]: ...


@overload
def register_signal_type(
    signal_type: None = None,
    *,
    type_name: str | None = None,
) -> Callable[[type[_SignalT]], type[_SignalT]]: ...


def register_signal_type(
    signal_type: type[_SignalT] | None = None,
    *,
    type_name: str | None = None,
) -> type[_SignalT] | Callable[[type[_SignalT]], type[_SignalT]]:
    """Register an external `Signal` subclass for config deserialization.

    Usable as ``@register_signal_type``, ``@register_signal_type(type_name="...")``,
    or ``register_signal_type(MySignal)``.
    """

    def decorator(cls: type[_SignalT]) -> type[_SignalT]:
        if not isinstance(cls, type) or not issubclass(cls, Signal) or cls is Signal:
            raise TypeError(f"{cls!r} must be a Signal subclass")
        resolved_name = str(
            type_name if type_name is not None else getattr(cls, "signal_type", cls.__name__)
        )
        existing = _BUILTINS.get(resolved_name) or _CUSTOM_SIGNAL_TYPES.get(resolved_name)
        if existing is not None and existing is not cls:
            raise ValueError(
                f"duplicate signal type {resolved_name!r}: "
                f"{existing.__module__}.{existing.__name__} and "
                f"{cls.__module__}.{cls.__name__}"
            )
        _CUSTOM_SIGNAL_TYPES[resolved_name] = cls
        return cls

    if signal_type is not None:
        return decorator(signal_type)
    return decorator


def unregister_signal_type(type_name: str) -> None:
    """Remove a previously registered custom signal type, if present."""
    _CUSTOM_SIGNAL_TYPES.pop(type_name, None)


def registered_signal_types() -> dict[str, type[Signal]]:
    """Return a copy of all built-in and registered custom signal types."""
    return dict(_signal_types())


def _construct_signal(type_name: str, params: Mapping[str, Any]) -> Signal:
    signal_type = _signal_types().get(type_name)
    if signal_type is None:
        raise ValueError(f"unknown signal type {type_name!r}")
    try:
        return signal_type(**dict(params))
    except TypeError as exc:
        raise ValueError(f"{type_name} signal has invalid params: {exc}") from exc


def _signal_types() -> dict[str, type[Signal]]:
    _import_env_signal_modules()
    if not _CUSTOM_SIGNAL_TYPES:
        return _BUILTINS
    merged = dict(_BUILTINS)
    merged.update(_CUSTOM_SIGNAL_TYPES)
    return merged


def _import_env_signal_modules() -> None:
    raw = os.environ.get(SIGNAL_MODULES_ENV, "")
    if not raw.strip():
        return
    for entry in raw.split(","):
        module_name = entry.strip()
        if not module_name or module_name in _IMPORTED_SIGNAL_MODULES:
            continue
        importlib.import_module(module_name)
        _IMPORTED_SIGNAL_MODULES.add(module_name)


__all__ = [
    "SIGNAL_MODULES_ENV",
    "deserialize_signal",
    "deserialize_signal_closure",
    "register_signal_type",
    "registered_signal_types",
    "require_reference",
    "unregister_signal_type",
]
