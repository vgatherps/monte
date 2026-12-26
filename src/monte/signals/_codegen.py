"""Read signal_sampling --describe-signals JSON on stdin and write Python on stdout."""

import argparse
import ast
import json
from keyword import iskeyword
import sys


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
    if not name.isidentifier() or iskeyword(name):
        raise ValueError(f"Not a Python identifier: {name!r}")
    return name


def _base(kind):
    return "Signal" if kind in ("number", "scalar") else f"_{_name(kind)}Value"


def _field(field):
    name, kind = _name(field["name"]), field["type"]
    if "kind" in field:
        base = _base(kind)
        if field["kind"] == "list":
            return f"Sequence[{base}]", f"_signal_list({name}, {name!r}, {base})"
        if field["kind"] == "optional":
            return f"{base} | None", f"_require_optional_signal({name!r}, {name}, {base})"
        if field["kind"] == "one":
            return base, f"_require_signal({name!r}, {name}, {base})"
        raise ValueError(f"Unknown input kind: {field['kind']}")

    hint, check = PARAMS[kind]
    options = ""
    if kind == "int":
        options = ", integer=True"
        field = {**field, "min": max(0, field.get("min", 0))}
    if kind == "choice":
        hint = "Literal[" + ", ".join(map(repr, field["choices"])) + "]"
        options = f", {tuple(field['choices'])!r}"
    for key in ("min", "gt", "whole", "to_float"):
        if key in field:
            options += f", {key}={field[key]!r}"
    value = f"_params.{check}({name!r}, {name}{options})"
    if field.get("nullable"):
        return f"{hint} | None", f"None if {name} is None else {value}"
    return hint, value


def _wrapper(signal, extension):
    name = _name(signal["name"])
    output = signal["outputs"]
    choices = output.get("choices", [])
    fields = {f["name"]: f for f in [*signal.get("inputs", []), *signal.get("params", [])]}
    if choices:
        selector = output["key"]
        fields[selector] = dict(output, name=selector, type="choice",
                                choices=[c["name"] for c in choices])
    keyword = signal.get("keyword_only", [])
    order = signal["args"] + keyword
    if set(order) != fields.keys() or len(order) != len(fields):
        raise ValueError(f"{name}: constructor arguments do not match fields")

    defaults = {}
    arguments, params, omit, properties = [], [], [], []
    for key in order:
        field = fields[key]
        hint, value = _field(field)
        if field.get("kind") == "optional" or "default" in field:
            defaults[key] = field.get("default")
        elif defaults and key not in keyword:
            raise ValueError(f"{name}: required argument {key!r} follows a default argument")
        if keyword and key == keyword[0]:
            arguments.append("        *,")
        default = f" = {defaults[key]!r}" if key in defaults else ""
        arguments.append(f"        {key}: {hint}{default},")
        params.append(f"            {key!r}: {value},")
        getter = f"self.params[{key!r}]"
        if field.get("omit_default"):
            omit.extend([f"        if params[{key!r}] == {defaults[key]!r}:",
                         f"            del params[{key!r}]"])
            getter = f"self.params.get({key!r}, {defaults[key]!r})"
        if field.get("to_float"):
            hint = hint.replace("int | float", "float")
        hint = hint.replace("Iterable[", "list[")
        properties.extend(["", "    @property", f"    def {key}(self) -> {hint}:",
                           f"        return {getter}"])
    for choice in choices:
        sibling = _name(choice["name"])
        properties.extend(["", "    @property", f"    def {sibling}(self) -> {name}:",
                           f"        return {name}(**{{**self.params, {selector!r}: {sibling!r}}})"])

    bases = {_base(c["type"]) for c in choices or [output]}
    if len(bases) != 1:
        raise ValueError(f"{name}: mixed output types in one signal are unsupported by the Python generator")
    yield ""
    yield ""
    if extension:
        yield "@register_signal_type"
    yield "@dataclass(frozen=True)"
    yield f"class {name}({bases.pop()}):"
    if signal.get("doc"):
        yield f"    {signal['doc']!r}"
    if defaults:
        yield f"    _defaults = {defaults!r}"
    instruments = tuple(k for k, f in fields.items() if f["type"] == "instrument" and k != "instrument")
    if instruments:
        yield f"    _instrument_fields = {instruments!r}"
    yield ""
    yield "    def __init__("
    yield "        self,"
    yield from arguments
    yield "    ) -> None:"
    yield "        params = {"
    yield from params
    yield "        }"
    yield from omit
    yield f"        super().__init__({name!r}, params)"
    yield from properties


def generate(schema, module=None):
    signals = schema["signals"]
    header = "# Generated by monte.signals._codegen"
    if module:
        from monte.signals import generated
        from monte.signals.serde import _builtin_signal_types

        builtins = _builtin_signal_types()
        signals = [s for s in signals if s["name"] not in builtins]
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
            used.add("SignalBase")
            custom.extend(["", "", f"class {base}(SignalBase):", "    pass"])

    lines = [header + ". Do not edit.", "from __future__ import annotations", ""]
    for package, names in (
        ("collections.abc", ["Iterable", "Mapping", "Sequence"]),
        ("dataclasses", ["dataclass"]),
        ("typing", ["Any", "Literal"]),
        ("monte.signals", ["_params", "register_signal_type"]),
        ("monte.signals.generated", shared),
        ("monte.signals.signal", ["Signal", "SignalBase", "_require_optional_signal", "_require_signal", "_signal_list"]),
    ):
        imports = ", ".join(name for name in names if name in used)
        if imports:
            lines.append(f"from {package} import {imports}")
    lines.extend(custom)
    lines.extend(wrappers)
    lines.extend(["", "", "__all__ = [", *(f"    {s['name']!r}," for s in signals), "]", ""])
    return "\n".join(lines)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--module", help="Generate an extension module with no built-in Signals.")
    sys.stdout.write(generate(json.load(sys.stdin), parser.parse_args().module))
