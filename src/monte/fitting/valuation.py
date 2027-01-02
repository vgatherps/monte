from __future__ import annotations

from collections.abc import Mapping, Sequence
import json
from pathlib import Path
from typing import Any

from monte.signals import deserialize_signal
from monte.signals.signal import Numeric, require

JsonObject = dict[str, Any]


def signal_to_dict(
    signal: Numeric,
    *,
    metadata: Mapping[str, Any] | None = None,
) -> JsonObject:
    """Serialize a Signal and its dependency closure to a JSON object."""
    require("signal", signal, Numeric)
    payload: JsonObject = {
        "valuation_id": signal.id,
        "signals": [dependency.to_json() for dependency in signal.closure()],
    }
    if metadata:
        payload["metadata"] = _json_clone(dict(metadata))
    return payload


def save_signal(
    path: str | Path,
    signal: Numeric,
    *,
    metadata: Mapping[str, Any] | None = None,
    indent: int | None = 2,
) -> Numeric:
    """Save a Signal and return the same Signal object."""
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(
        f"{json.dumps(signal_to_dict(signal, metadata=metadata), indent=indent, sort_keys=True)}\n",
        encoding="utf-8",
    )
    return signal


def load_signal(path: str | Path, *, actor_index: int = 0) -> Numeric:
    """Load a Signal from a saved signal closure or compatible strategy JSON."""
    path = Path(path)
    with path.open(encoding="utf-8") as handle:
        payload = json.load(handle)
    if not isinstance(payload, Mapping):
        raise ValueError(f"{path} must contain a JSON object")
    return signal_from_dict(payload, actor_index=actor_index)


def signal_from_dict(
    payload: Mapping[str, Any],
    *,
    actor_index: int = 0,
) -> Numeric:
    """Deserialize a Signal from a saved signal closure or strategy JSON object."""
    artifact = _json_clone(dict(payload))
    if isinstance(artifact.get("strategy"), Mapping):
        artifact = artifact["strategy"]

    signals = _normalize_signal_specs(artifact.get("signals") or artifact.get("signal_specs"))
    valuation_id = artifact.get("valuation_id") or artifact.get("valuation_signal_id")

    valuation = artifact.get("valuation")
    if valuation_id is None and isinstance(valuation, str):
        valuation_id = valuation
    elif isinstance(valuation, Mapping):
        valuation_id = valuation_id or valuation.get("id")
        if "id" in valuation and "type" in valuation:
            signals = _normalize_signal_specs([*signals, valuation])

    if valuation_id is None and isinstance(artifact.get("actors"), list):
        actor_valuations = [
            actor.get("valuation")
            for actor in artifact["actors"]
            if isinstance(actor, Mapping) and isinstance(actor.get("valuation"), str)
        ]
        if actor_valuations:
            try:
                valuation_id = actor_valuations[actor_index]
            except IndexError as exc:
                raise ValueError(
                    f"actor_index {actor_index} is out of range for valuation actors"
                ) from exc

    if (
        valuation_id is None
        and isinstance(artifact.get("id"), str)
        and isinstance(artifact.get("type"), str)
    ):
        valuation_id = artifact["id"]
        signals = _normalize_signal_specs([*signals, artifact])

    if not isinstance(valuation_id, str):
        raise ValueError("signal JSON must include valuation_id or a usable signal spec")

    if valuation_id.partition(".")[0] not in {str(signal["id"]) for signal in signals}:
        raise ValueError(f"signal JSON is missing root signal spec: {valuation_id}")

    return require("valuation", deserialize_signal(valuation_id, signals), Numeric)


def _normalize_signal_specs(value: Any) -> list[JsonObject]:
    if value is None:
        return []
    if isinstance(value, Mapping):
        raw_signals = []
        for key, signal in value.items():
            if not isinstance(signal, Mapping):
                raise ValueError("signal mapping values must be objects")
            copied = _json_clone(dict(signal))
            copied.setdefault("id", str(key))
            raw_signals.append(copied)
    elif isinstance(value, Sequence) and not isinstance(value, str | bytes | bytearray):
        raw_signals = list(value)
    else:
        raise ValueError("signals must be a list or mapping")

    signals: dict[str, JsonObject] = {}
    for signal in raw_signals:
        if not isinstance(signal, Mapping):
            raise ValueError("each signal spec must be an object")
        copied = _json_clone(dict(signal))
        if not isinstance(copied.get("id"), str) or not isinstance(copied.get("type"), str):
            raise ValueError(f"signal spec must contain string id and type: {copied}")
        previous = signals.get(str(copied["id"]))
        if previous is not None and previous != copied:
            raise ValueError(f"duplicate signal id with different specs: {copied['id']}")
        signals[str(copied["id"])] = copied
    return list(signals.values())


def _json_clone(value: Any) -> Any:
    return json.loads(json.dumps(value))
