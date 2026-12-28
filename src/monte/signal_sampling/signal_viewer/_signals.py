from __future__ import annotations

from collections.abc import Mapping, Sequence
from typing import Any

from monte.signals import Signal, registered_signal_types
from monte.signals.serde import _needs_upgrade, _upgrade_signals

from ._types import JsonObject


def _signal_tree(signal: Signal) -> JsonObject:
    return {
        "id": signal.id,
        "label": signal.readable_str(),
        "children": [
            _signal_tree_child(role, dependency)
            for role, dependency in _signal_dependency_roles(signal)
        ],
    }


def _signal_tree_child(role: str, signal: Signal) -> JsonObject:
    node = _signal_tree(signal)
    node["role"] = role
    return node


def _signal_dependency_roles(signal: Signal) -> list[tuple[str, Signal]]:
    roles: list[tuple[str, Signal]] = []
    for key, value in signal.params.items():
        roles.extend(_signal_roles_in_value(str(key), value))
    return roles


def _signal_roles_in_value(role: str, value: Any) -> list[tuple[str, Signal]]:
    if isinstance(value, Signal):
        return [(role, value)]
    if isinstance(value, Mapping):
        roles: list[tuple[str, Signal]] = []
        for key, item in value.items():
            roles.extend(_signal_roles_in_value(f"{role}.{key}", item))
        return roles
    if isinstance(value, Sequence) and not isinstance(value, str | bytes | bytearray):
        roles = []
        for index, item in enumerate(value):
            item_role = f"s{index}" if role == "signals" else f"{role}[{index}]"
            roles.extend(_signal_roles_in_value(item_role, item))
        return roles
    return []


def _signal_trees_from_specs(
    root_ids: Sequence[str],
    signal_specs: Sequence[Mapping[str, Any]],
    *,
    labels: Mapping[str, str] | None = None,
) -> list[JsonObject]:
    aliases: dict[str, str] = {}
    if _needs_upgrade(signal_specs):
        upgraded = _upgrade_signals(list(signal_specs))
        signal_specs = upgraded["signals"]
        aliases = upgraded["aliases"]
    by_id = _signal_specs_by_id(signal_specs)
    label_by_id = labels or {}
    # A saved trace records the old ids, even though the edges now use named outputs.
    trace_ids = {ref: old for old, ref in aliases.items() if ref not in label_by_id}
    trees = []
    for root_id in root_ids:
        ref = aliases.get(root_id, root_id)
        if ref.partition(".")[0] in by_id:
            trees.append(_signal_tree_from_spec(ref, by_id, label_by_id, trace_ids, set()))
    return trees


def _signal_tree_from_spec(
    signal_id: str,
    signal_specs_by_id: Mapping[str, Mapping[str, Any]],
    labels: Mapping[str, str],
    trace_ids: Mapping[str, str],
    seen: set[str],
) -> JsonObject:
    node_id, dot, output = signal_id.partition(".")
    spec = signal_specs_by_id[node_id]
    next_seen = {*seen, signal_id}
    children = []
    for role, dependency_id in _signal_spec_dependency_roles(spec, signal_specs_by_id):
        if dependency_id in next_seen:
            continue
        child = _signal_tree_from_spec(
            dependency_id,
            signal_specs_by_id,
            labels,
            trace_ids,
            next_seen,
        )
        child["role"] = role
        children.append(child)

    trace_id = trace_ids.get(signal_id, signal_id)
    return {
        "id": trace_id,
        "label": labels.get(trace_id) or _signal_spec_label(spec) + dot + output,
        "children": children,
    }


def _signal_specs_by_id(
    signal_specs: Sequence[Mapping[str, Any]],
) -> dict[str, Mapping[str, Any]]:
    by_id: dict[str, Mapping[str, Any]] = {}
    for spec in signal_specs:
        signal_id = spec.get("id")
        if isinstance(signal_id, str):
            by_id.setdefault(signal_id, spec)
    return by_id


def _signal_spec_label(spec: Mapping[str, Any]) -> str:
    signal_id = spec.get("id")
    signal_type = spec.get("type")
    if isinstance(signal_type, str):
        instrument = spec.get("instrument")
        if isinstance(instrument, str):
            return f"{signal_type}({instrument})"
        if isinstance(signal_id, str):
            return signal_id
        return signal_type
    return str(signal_id) if isinstance(signal_id, str) else "<signal>"


def _signal_spec_dependency_roles(
    spec: Mapping[str, Any],
    signal_specs_by_id: Mapping[str, Mapping[str, Any]],
) -> list[tuple[str, str]]:
    roles: list[tuple[str, str]] = []
    cls = registered_signal_types().get(str(spec.get("type")))
    inputs = getattr(cls, "_inputs", ())
    for key in inputs:
        value = spec.get(key)
        if isinstance(value, str) and value.partition(".")[0] in signal_specs_by_id:
            roles.append((key, value))
        elif isinstance(value, (list, tuple)):
            for index, ref in enumerate(value):
                if isinstance(ref, str) and ref.partition(".")[0] in signal_specs_by_id:
                    role = f"s{index}" if key == "signals" else f"{key}[{index}]"
                    roles.append((role, ref))
    return roles
