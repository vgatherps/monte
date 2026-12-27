from collections.abc import Iterator, Mapping
from typing import Any

from .signal import Signal


def _ref(value: Any) -> str:
    if isinstance(value, Signal):
        if value.name == "Constant":
            return str(value.params["value"])
        return value.name
    if isinstance(value, list | tuple):
        return "[" + ", ".join(_ref(item) for item in value) + "]"
    if isinstance(value, Mapping):
        return "{" + ", ".join(f"{key}: {_ref(item)}" for key, item in value.items()) + "}"
    return str(value)


def _label(signal: Signal) -> str:
    if signal.name == "Expression":
        return f"Expression({signal.params['expression']})"
    defaults = signal._defaults
    params = ", ".join(
        f"{key}={len(value) if isinstance(value, list | tuple) and (key == 'trees' or len(value) > 4) else _ref(value)}"
        for key, value in signal.params.items() if key not in defaults or value != defaults[key]
    )
    return f"{signal.name}({params})"


def readable_str(signal: Signal, expand: bool = False) -> str:
    label = _label(signal)
    if not expand:
        return label
    inputs = signal.params["signals"] if signal.name == "Expression" else signal.params
    expanded_dependencies = [
        (dependency_label, readable_str(dependency, True).splitlines())
        for dependency_label, dependency in _dependencies(inputs)
    ]
    if signal.name == "Expression" and len(expanded_dependencies) == 1:
        dependency_label, dependency_lines = expanded_dependencies[0]
        if len(dependency_lines) == 1 and label.endswith(")"):
            return f"{label[:-1]}, {dependency_label}={dependency_lines[0]})"
    if signal.name == "Expression" and signal.params["expression"] == "s0+s1" and len(expanded_dependencies) == 2:
        (_, first), (_, second) = expanded_dependencies
        if len(first) > 1 or len(second) > 1:
            lines = ["Expression(", *("  " + line for line in first), "  + " + second[0]]
            lines.extend("    " + line for line in second[1:])
            return "\n".join([*lines, ")"])
    if signal.name == "LinearCombination":
        lines = ["LinearCombination("]
        for weight, (_, term) in zip(signal.params["weights"], expanded_dependencies):
            label = f"{weight:+.6g}" if 0 < abs(weight) < 1e-6 else f"{weight:+.6f}".rstrip("0").rstrip(".")
            lines.append(f"  {label} * {term[0]}")
            lines.extend("    " + line for line in term[1:])
        return "\n".join([*lines, ")"])
    lines = [label]
    for dependency_label, dependency_lines in expanded_dependencies:
        lines.append(f"  {dependency_label}: {dependency_lines[0]}")
        lines.extend(f"  {line}" for line in dependency_lines[1:])
    return "\n".join(lines)


def _dependencies(value: Any, role: str = "") -> Iterator[tuple[str, Signal]]:
    if isinstance(value, Signal):
        yield role, value
    elif isinstance(value, Mapping):
        for key, item in value.items():
            name = str(key).removesuffix("_signal").removeprefix("signal_if_")
            yield from _dependencies(item, f"{role}.{name}" if role else name)
    elif isinstance(value, list | tuple):
        for index, item in enumerate(value):
            yield from _dependencies(item, f"{role}[{index}]" if role else f"s{index}")
