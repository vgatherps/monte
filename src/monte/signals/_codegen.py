"""Read signal_sampling --describe-signals JSON on stdin and write Python on stdout."""

import argparse
import ast
import json
from keyword import iskeyword
import sys

from . import _params
from .signal import Number


# Positional calls predate the schema's inputs-before-settings order.
_ORDER = {
    "Expression": ("expression", "signals"),
    "LinearCombination": ("weights", "signals"),
    "TreeEnsemble": ("signals", "trees", "base_margin", "link", "allow_missing", "clock"),
}

_OMIT_DEFAULTS = {
    "Accumulator": ("invalid_as_zero",),
    "ImpliedApy": ("is_yt_price",),
    "TreeEnsemble": ("base_margin", "link", "allow_missing", "clock"),
    "VolumeClockedEMA": ("bias_corrected",),
}

PARAMS = {
    "float": ("int | float", "number"),
    "int": ("int", "number"),
    "floats": ("Iterable[int | float]", "numbers"),
    "trees": ("Iterable[Mapping[str, Any]]", "trees"),
    "bool": ("bool", "boolean"),
    "string": ("str", "string"),
    "instrument": ("str", "string"),
    "choice": ("str", "string"),
}


def _name(name):
    if not name.isidentifier() or iskeyword(name) or name.startswith("_"):
        raise ValueError(f"Not a public Python identifier: {name!r}")
    return name


def _keys(data, *allowed):
    unknown = data.keys() - set(allowed)
    if unknown:
        raise ValueError(f"Unknown fields: {sorted(unknown)}")


def _base(kind):
    return {"number": "Number", "text": "Text"}.get(kind, _name(kind))


def _field(field):
    name, kind = field["name"], field["type"]
    if "kind" in field:
        _keys(field, "name", "type", "kind")
        base = _base(kind)
        hint = "Number | float" if kind == "number" else base
        check = f"_input({name!r}, {name}, {base})"
        if field["kind"] == "list":
            return f"Sequence[{hint}]", f"_signal_list({name!r}, {name}, {base})"
        if field["kind"] == "optional":
            return f"{hint} | None", f"None if {name} is None else {check}"
        if field["kind"] == "one":
            return hint, check
        raise ValueError(f"Unknown input kind: {field['kind']}")

    _keys(field, "name", "type", "default", "nullable", "choices", "min", "gt")
    hint, check = PARAMS[kind]
    options = ""
    if kind == "int":
        options = ", integer=True"
        field = {**field, "min": max(0, field.get("min", 0))}
    if kind == "choice":
        hint = "Literal[" + ", ".join(map(repr, field["choices"])) + "]"
        options = f", {tuple(field['choices'])!r}"
    for key in ("min", "gt"):
        if key in field:
            options += f", {key}={field[key]!r}"
    value = f"_params.{check}({name!r}, {name}{options})"
    if field.get("nullable"):
        return f"{hint} | None", f"None if {name} is None else {value}"
    return hint, value


def _default(field):
    value = field.get("default")
    if isinstance(value, float):
        return _params.number(field["name"], value)
    if field["type"] == "floats" and value is not None:
        return _params.numbers(field["name"], value)
    return value


def _wrapper(signal, extension):
    _keys(signal, "name", "doc", "inputs", "params", "outputs")
    name = _name(signal["name"])
    output = signal["outputs"]
    choices = output.get("choices", [])
    if choices:
        _keys(output, "key", "choices", "default")
    else:
        _keys(output, "type")
    fields = [*signal.get("inputs", ()), *signal.get("params", ())]
    used = {"id", "type", "name", "params", "self", "super", *dir(Number)}
    for field in fields:
        key = _name(field["name"])
        if key in used:
            raise ValueError(f"{name}: conflicting field {key!r}")
        used.add(key)
    selector = output.get("key")
    if choices:
        if _name(selector) in used:
            raise ValueError(f"{name}: conflicting selector {selector!r}")
        for choice in choices:
            _keys(choice, "name", "type")
        fields.append({"name": selector, "type": "choice", "choices": [c["name"] for c in choices]})

    defaults = {f["name"]: _default(f) for f in fields
                if f.get("kind") == "optional" or "default" in f}
    if "default" in output:
        defaults[selector] = output["default"]
    by_name = {f["name"]: f for f in fields}
    order = _ORDER.get(name) or sorted(by_name, key=defaults.__contains__)
    if set(order) != by_name.keys():
        raise ValueError(f"{name}: constructor arguments do not match fields")
    arguments, params, properties = [], [], []
    for key in order:
        if name == "Accumulator" and key == "invalid_as_zero":
            arguments.append("        *,")
        hint, value = _field(by_name[key])
        default = f" = {defaults[key]!r}" if key in defaults else ""
        arguments.append(f"        {key}: {hint}{default},")
        params.append(f"            {key!r}: {value},")
        hint = hint.replace("Iterable[", "Sequence[").replace("Number | float", "Number")
        properties.append(f"    {key} = Param[{hint}]()")

    yield ""
    yield ""
    if extension:
        yield "@register_signal_type"
    types = {choice["name"]: _base(choice["type"]) for choice in choices}
    if len(set(types.values())) > 1:
        yield f"def {name}("
        yield from (arg[4:] for arg in arguments)
        yield f") -> {' | '.join(dict.fromkeys(types.values()))}:"
        yield "    params = {"
        yield from (line[4:] for line in params)
        yield "    }"
        mapping = ", ".join(f"{key!r}: {kind}" for key, kind in types.items())
        yield f"    return {{{mapping}}}[{selector}]({name!r}, params)"
        return
    base = next(iter(types.values())) if types else _base(output["type"])
    yield f"class {name}({base}):"
    if signal.get("doc"):
        yield f"    {signal['doc']!r}"
    if defaults:
        yield f"    _defaults = {defaults!r}"
    instruments = tuple(k for k, f in by_name.items() if f["type"] == "instrument" and k != "instrument")
    if instruments:
        yield f"    _instrument_fields = {instruments!r}"
    yield ""
    if properties:
        yield from properties
        yield ""
    yield "    def __init__("
    yield "        self,"
    yield from arguments
    yield "    ) -> None:"
    yield "        params = {"
    yield from params
    yield "        }"
    for key in _OMIT_DEFAULTS.get(name, ()):
        yield f"        if params[{key!r}] == {defaults[key]!r}:"
        yield f"            del params[{key!r}]"
    yield f"        super().__init__({name!r}, params)"


def generate(schema, module=None):
    _keys(schema, "signals", "custom_types")
    signals = schema["signals"]
    header = "# Generated by monte.signals._codegen"
    if module:
        from monte.signals import generated
        from monte.signals.serde import _BUILTINS

        signals = [s for s in signals if s["name"] not in _BUILTINS]
        header += f" --module {module}"

    wrappers = [line for signal in signals for line in _wrapper(signal, module)]
    used = {node.id for node in ast.walk(ast.parse("\n".join(wrappers))) if isinstance(node, ast.Name)}
    custom = []
    shared = []
    for kind in schema["custom_types"]:
        base = _base(kind)
        if base not in used:
            continue
        if module and hasattr(generated, base):
            shared.append(base)
        else:
            used.add("Signal")
            custom.extend(["", "", f"class {base}(Signal):", "    pass"])

    lines = [header + ". Do not edit.", "from __future__ import annotations", ""]
    for package, names in (
        ("collections.abc", ["Iterable", "Mapping", "Sequence"]),
        ("typing", ["Any", "Literal"]),
        ("monte.signals", ["_params", "register_signal_type"]),
        ("monte.signals.generated", shared),
        ("monte.signals.signal", ["Number", "Param", "Signal", "Text", "_input", "_signal_list"]),
    ):
        imports = ", ".join(name for name in names if name in used)
        if imports:
            lines.append(f"from {package} import {imports}")
    lines.extend(custom)
    lines.extend(wrappers)
    exports = [s["name"] for s in signals]
    lines.extend(["", "", "__all__ = [", *(f"    {name!r}," for name in exports), "]", ""])
    return "\n".join(lines)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--module", help="Generate an extension module with no built-in Signals.")
    sys.stdout.write(generate(json.load(sys.stdin), parser.parse_args().module))
