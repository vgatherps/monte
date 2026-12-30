from __future__ import annotations

from dataclasses import dataclass
import json
import os
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from monte._cargo import (
    CARGO_MANIFEST_PATH_ENV,
    SIGNAL_SAMPLING_BINARY_ENV,
    STRATEGY_SIMULATION_BINARY_ENV,
    cargo_manifest_path,
    cargo_target_args,
    prebuilt_binary_override,
)
from monte.deployment.hosts import HostDeployConfig, build_host_deploy_plan
from monte.deployment.release_ship import build_release_ship_plan
from monte.deployment.services import DeploymentConfig
from monte.signal_sampling.sampling import _sampling_command
from monte.signals import (
    Midpoint,
    SIGNAL_MODULES_ENV,
    Number,
    deserialize_signal,
    register_signal_type,
    registered_signal_types,
    unregister_signal_type,
)
from monte.signals._codegen import generate

ROOT = Path(__file__).resolve().parents[1]
EXAMPLE = ROOT / "examples" / "extension-repo"
SERVICES = {
    "repo_path": "/srv/monte",
    "colo": "fal",
    "user": "monte",
    "group": "monte",
    "market_data_root": "/data/market_data",
    "catalog_root": "/data/catalog",
    "rclone_remote": "remote:bucket",
    "rclone_config_path": "/etc/monte/rclone.conf",
}


class CustomSignalRegistrationTests(unittest.TestCase):
    def tearDown(self) -> None:
        for name in ("TestSpreadBps", "RenamedCustomSignal", "SpreadBps"):
            unregister_signal_type(name)

    def test_register_and_deserialize_custom_signal(self) -> None:
        @register_signal_type
        @dataclass(frozen=True)
        class TestSpreadBps(Number):
            _inputs = ()

            def __init__(self, instrument: str, scale: float = 1.0) -> None:
                super().__init__(
                    name="TestSpreadBps",
                    params={"instrument": instrument, "scale": scale},
                )

        # Re-registering the exact same class is idempotent.
        register_signal_type(TestSpreadBps)

        custom = TestSpreadBps("BINANCE.BTCUSDT", scale=2.5)
        composed = custom + Midpoint("BINANCE.BTCUSDT")
        specs = [item.to_json() for item in composed.closure()]
        rebuilt = deserialize_signal(composed.id, specs)
        self.assertEqual(rebuilt, composed)
        self.assertIn("TestSpreadBps", registered_signal_types())

    def test_custom_signal_keeps_its_input_and_feed_after_loading(self) -> None:
        from monte.fitting import load_signal, save_signal

        @register_signal_type
        class CustomPrice(Number):
            _inputs = ("source",)

            def __init__(self, source: Number) -> None:
                super().__init__("CustomPrice", {"source": source})

        self.addCleanup(unregister_signal_type, "CustomPrice")
        price = Midpoint("EX.A")
        with TemporaryDirectory() as tmp:
            path = Path(tmp) / "price.json"
            save_signal(path, CustomPrice(price))
            loaded = load_signal(path)
        self.assertEqual(loaded.dependencies(), [price])
        self.assertEqual(loaded.required_instruments, {"EX.A"})

    def test_registration_requires_an_input_declaration(self) -> None:
        class Undeclared(Number):
            pass

        self.addCleanup(unregister_signal_type, "Undeclared")
        with self.assertRaisesRegex(TypeError, "_inputs"):
            register_signal_type(Undeclared)

    def test_registration_requires_a_tuple_of_input_names(self) -> None:
        class InvalidInputs(Number):
            pass

        self.addCleanup(unregister_signal_type, "InvalidInputs")
        for inputs in ("source", ["source"], ("source", 1)):
            with self.subTest(inputs=inputs):
                InvalidInputs._inputs = inputs
                with self.assertRaisesRegex(TypeError, "_inputs.*tuple of strings"):
                    register_signal_type(InvalidInputs)

    def test_register_with_explicit_type_name_and_conflict_checks(self) -> None:
        @register_signal_type(type_name="RenamedCustomSignal")
        @dataclass(frozen=True)
        class InternalName(Number):
            _inputs = ()

            def __init__(self, instrument: str) -> None:
                super().__init__(
                    name="RenamedCustomSignal",
                    params={"instrument": instrument},
                )

        sig = InternalName("BINANCE.BTCUSDT")
        self.assertEqual(
            deserialize_signal(sig.id, [item.to_json() for item in sig.closure()]), sig
        )

        @dataclass(frozen=True)
        class Conflicting(Number):
            _inputs = ()

            def __init__(self, instrument: str) -> None:
                super().__init__(
                    name="RenamedCustomSignal",
                    params={"instrument": instrument},
                )

        with self.assertRaises(ValueError):
            register_signal_type(Conflicting, type_name="RenamedCustomSignal")

        with self.assertRaises(ValueError):
            register_signal_type(Conflicting, type_name="Midpoint")

        with self.assertRaises(TypeError):
            register_signal_type(object)  # type: ignore[arg-type]

    def test_example_signal_module_is_current(self) -> None:
        binary = prebuilt_binary_override("MONTE_EXTENSION_REPO_BINARY")
        command = [binary] if binary else [
            "cargo", "run", "-q", "--locked", "-p", "monte-signal-sampling",
            "--example", "extension_repo", "--",
        ]
        dump = subprocess.check_output([*command, "--describe-signals"], cwd=ROOT, text=True)
        expected = generate(json.loads(dump), module="my_signals")
        self.assertEqual((EXAMPLE / "python" / "my_signals.py").read_text(), expected)

    def test_env_signal_module_lazy_discovery(self) -> None:
        example_python = str(EXAMPLE / "python")
        sys.path.insert(0, example_python)
        try:
            sys.modules.pop("my_signals", None)
            from monte.signals import serde as signal_serde

            signal_serde._IMPORTED_SIGNAL_MODULES.discard("my_signals")
            with patch.dict(os.environ, {SIGNAL_MODULES_ENV: "my_signals"}):
                types = registered_signal_types()
                self.assertIn("SpreadBps", types)
                spread_cls = types["SpreadBps"]
                sig = spread_cls("BINANCE.BTCUSDT")
                specs = [item.to_json() for item in sig.closure()]
                self.assertEqual(deserialize_signal(sig.id, specs), sig)
                self.assertEqual(specs[0]["type"], "SpreadBps")
        finally:
            sys.path.remove(example_python)
            sys.modules.pop("my_signals", None)


class CargoAndDeploymentOverrideTests(unittest.TestCase):
    def test_cargo_manifest_and_binary_overrides(self) -> None:
        manifest = EXAMPLE / "Cargo.toml"
        env = {CARGO_MANIFEST_PATH_ENV: str(manifest)}
        self.assertEqual(cargo_manifest_path(env), manifest.resolve())
        self.assertEqual(
            cargo_target_args("monte-signal-sampling", "signal_sampling", env),
            ["--manifest-path", str(manifest.resolve()), "--bin", "signal_sampling"],
        )
        self.assertEqual(
            _sampling_command(None, env),
            [
                "cargo",
                "run",
                "-q",
                "--manifest-path",
                str(manifest.resolve()),
                "--bin",
                "signal_sampling",
                "--",
            ],
        )

        bin_env = {
            SIGNAL_SAMPLING_BINARY_ENV: "/opt/custom/signal_sampling",
            STRATEGY_SIMULATION_BINARY_ENV: "/opt/custom/strategy_simulation",
        }
        self.assertEqual(
            prebuilt_binary_override(SIGNAL_SAMPLING_BINARY_ENV, bin_env),
            Path("/opt/custom/signal_sampling"),
        )
        self.assertEqual(
            prebuilt_binary_override(STRATEGY_SIMULATION_BINARY_ENV, bin_env),
            Path("/opt/custom/strategy_simulation"),
        )
        self.assertEqual(
            _sampling_command(None, bin_env),
            ["/opt/custom/signal_sampling"],
        )

    def test_host_and_ship_release_plans_forward_extension_manifest(self) -> None:
        services = DeploymentConfig.from_dict(SERVICES)
        build_host = HostDeployConfig.from_dict(
            {
                "host": "203.0.113.10",
                "bootstrap": False,
                "install_services": False,
                "extension_manifest": "/srv/my-extension-repo/Cargo.toml",
            }
        )
        target_host = HostDeployConfig.from_dict(
            {
                "host": "203.0.113.11",
                "bootstrap": False,
                "install_services": False,
            }
        )

        host_plan = build_host_deploy_plan(
            host_config=build_host,
            services_config=services,
            services_config_path="/tmp/services.json",
            check_commit=False,
        )
        build_actions = [a for a in host_plan.actions if a.description == "build release binaries"]
        self.assertEqual(len(build_actions), 1)
        self.assertIn(
            "--extension-manifest /srv/my-extension-repo/Cargo.toml",
            " ".join(build_actions[0].argv),
        )

        ship_plan = build_release_ship_plan(
            build_host=build_host,
            target_hosts=[target_host],
            services_config=services,
            staging_token="test-token",
        )
        self.assertIn(
            "--extension-manifest /srv/my-extension-repo/Cargo.toml",
            " ".join(ship_plan.actions[0].argv),
        )

        ship_plan_override = build_release_ship_plan(
            build_host=target_host,
            target_hosts=[build_host],
            services_config=services,
            staging_token="test-token",
            extension_manifest="/srv/override/Cargo.toml",
        )
        self.assertIn(
            "--extension-manifest /srv/override/Cargo.toml",
            " ".join(ship_plan_override.actions[0].argv),
        )


if __name__ == "__main__":
    unittest.main()
