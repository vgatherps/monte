from __future__ import annotations

from collections.abc import Mapping, Sequence
import importlib
import os
import re
from types import UnionType
from typing import Any, Callable, TypeVar, overload

from . import book, component, generated, market_update, rates, trade
from monte._hashing import canonical_json_digest
from .signal import Integer, Number, Signal, Text, _Node, require

SIGNAL_MODULES_ENV = "MONTE_SIGNAL_MODULES"
_Constructor = Callable[..., _Node]
_ConstructorT = TypeVar("_ConstructorT", bound=_Constructor)
_BUILTINS: dict[str, _Constructor] = {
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
_CUSTOM_SIGNAL_TYPES: dict[str, _Constructor] = {}
_IMPORTED_SIGNAL_MODULES: set[str] = set()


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


def _signal_ref(reference: str, lookup: Callable[[str], _Node]) -> Signal:
    if not isinstance(reference, str):
        raise ValueError(f"expected a signal id, got {reference!r}")
    node_id, dot, output = reference.partition(".")
    try:
        node = lookup(node_id)
    except KeyError as exc:
        raise ValueError(f"missing signal spec for {node_id}") from exc
    if isinstance(node, Signal):
        if dot:
            raise ValueError(f"{node_id} has one output; use its id without .{output}")
        return node
    if output not in node._outputs:
        raise ValueError(f"{reference} needs one of: {', '.join(node._outputs)}")
    return getattr(node, output)


def deserialize_signal_closure(
    signal_specs: Sequence[Mapping[str, Any]],
) -> dict[str, _Node]:
    """Load one graph, keyed by the ids used in the saved file."""
    constructors = registered_signal_types()
    specs = _index_specs(signal_specs)
    nodes: dict[str, _Node] = {}
    visiting: list[str] = []

    def resolve(value: Any) -> Signal | list[Signal] | None:
        if value is None:
            return None
        if isinstance(value, list | tuple):
            return [_signal_ref(item, build) for item in value]
        return _signal_ref(value, build)

    def build(node_id: str) -> _Node:
        if node_id in nodes:
            return nodes[node_id]
        if node_id in visiting:
            raise ValueError(f"signal dependency cycle: {' -> '.join([*visiting, node_id])}")
        spec = specs[node_id]
        visiting.append(node_id)
        name = spec["type"]
        constructor = constructors.get(name)
        if constructor is None:
            raise ValueError(f"unknown signal type {name!r}")
        inputs = constructor._inputs
        params = {
            k: resolve(v) if k in inputs else v
            for k, v in spec.items() if k not in ("id", "type")
        }
        try:
            node = require(name, constructor(**params), _Node)
        except TypeError as exc:
            outputs = getattr(constructor, "_outputs", ())
            hint = ""
            if outputs:
                refs = ", ".join(f"<id>.{key}" for key in outputs)
                hint = f". Select outputs by reference, not a setting: {refs}"
            raise ValueError(f"{name} signal has invalid params: {exc}{hint}") from exc
        if node.id != node_id and not _stored_id_matches(spec, node_id):
            raise ValueError(f"deserialized {name} id mismatch: expected {node_id}, got {node.id}")
        visiting.pop()
        nodes[node_id] = node
        return node

    for node_id in specs:
        build(node_id)
    return nodes


def _stored_id_matches(spec: Mapping[str, Any], signal_id: str) -> bool:
    """Whether `signal_id` is the ID of `spec`'s params exactly as stored.

    A file saved before a venue rename (`KURU.MONUSDC`, now `KURU1.MONUSDC`)
    keeps the IDs of its old names, but its Signals load under the current name.
    """
    params = {key: value for key, value in spec.items() if key not in {"id", "type"}}
    return signal_id == f"{spec['type']}:{canonical_json_digest(params, 16)}"


def deserialize_signal(
    signal_id: str,
    signal_specs: Sequence[Mapping[str, Any]],
) -> Signal:
    """Deserialize one output from a complete signal closure."""
    return _signal_ref(signal_id, deserialize_signal_closure(signal_specs).__getitem__)


def _index_specs(signal_specs: Sequence[Mapping[str, Any]]) -> dict[str, Mapping[str, Any]]:
    specs: dict[str, Mapping[str, Any]] = {}
    for spec in signal_specs:
        if not isinstance(spec, Mapping):
            raise ValueError("each signal spec must be an object")
        node_id = spec.get("id")
        if not isinstance(node_id, str) or not isinstance(spec.get("type"), str):
            raise ValueError(f"signal spec must contain string id and type: {spec}")
        if specs.setdefault(node_id, spec) != spec:
            raise ValueError(f"duplicate signal id with different specs: {node_id}")
    return specs


@overload
def register_signal_type(
    signal_type: _ConstructorT,
    *,
    type_name: str | None = None,
) -> _ConstructorT: ...


@overload
def register_signal_type(
    signal_type: None = None,
    *,
    type_name: str | None = None,
) -> Callable[[_ConstructorT], _ConstructorT]: ...


def register_signal_type(
    signal_type: _ConstructorT | None = None,
    *,
    type_name: str | None = None,
) -> _ConstructorT | Callable[[_ConstructorT], _ConstructorT]:
    """Register an external signal constructor for config deserialization.

    Usable as ``@register_signal_type``, ``@register_signal_type(type_name="...")``,
    or ``register_signal_type(MySignal)``.
    """

    def decorator(cls: _ConstructorT) -> _ConstructorT:
        if not callable(cls) or (
            isinstance(cls, type) and (not issubclass(cls, _Node) or cls in (_Node, Signal, Number, Integer, Text))
        ):
            raise TypeError(f"{cls!r} must be a signal constructor")
        inputs = getattr(cls, "_inputs", None)
        if not isinstance(inputs, tuple) or not all(isinstance(name, str) for name in inputs):
            raise TypeError(
                f"{cls.__name__}._inputs must be a tuple of strings: "
                "add _inputs = ('source',) for an input named source or _inputs = () for none"
            )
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
    constructor = _CUSTOM_SIGNAL_TYPES.pop(type_name, None)
    if isinstance(constructor, type) and hasattr(constructor, "_variants"):
        for kind, variant in constructor._variants.items():
            if variant is constructor:
                del constructor._variants[kind]
                break


def registered_signal_types() -> dict[str, _Constructor]:
    """Return a copy of all built-in and registered custom signal types."""
    _import_env_signal_modules()
    return {**_BUILTINS, **_CUSTOM_SIGNAL_TYPES}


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
