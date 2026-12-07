import importlib.util
import json
import os
import tempfile
import unittest
from pathlib import Path
from unittest import mock
import sys

SCRIPT = (
    Path(__file__).parent.parent.parent
    / "agent"
    / "skills"
    / "global"
    / "raw-inbox-memory"
    / "scripts"
    / "capture.py"
)
spec = importlib.util.spec_from_file_location("raw_inbox_capture", SCRIPT)
capture_mod = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = capture_mod
spec.loader.exec_module(capture_mod)


MANAGEMENT = "00-09 System/00 Management"


def jdex_tree(vault: Path, registry_entries: list[dict]) -> None:
    """A JDex tree with the management area folders and a registry giving the roles."""
    for folder in ("00.01 Intake", "00.02 Tasks", "00.03 Journal"):
        (vault / MANAGEMENT / folder).mkdir(parents=True, exist_ok=True)
    (vault / "jdex-registry.json").write_text(json.dumps({"entries": registry_entries}), encoding="utf-8")


INTAKE_ROLE = {"jd_id": "00.01", "label": "Intake", "state": "management", "role": "intake"}


class RawInboxCaptureTests(unittest.TestCase):
    def test_writes_append_only_raw_markdown_into_the_intake_folder(self):
        with tempfile.TemporaryDirectory() as td:
            vault = Path(td)
            jdex_tree(vault, [INTAKE_ROLE])
            path = capture_mod.capture(
                vault,
                kind="preference",
                source="test-agent",
                text="I prefer short status updates.",
                context="personal assistant test",
            )
            self.assertTrue(path.exists())
            self.assertEqual(path.parent, vault / MANAGEMENT / "00.01 Intake" / "Raw")
            body = path.read_text(encoding="utf-8")
            self.assertIn('kind: "preference"', body)
            self.assertIn('source: "test-agent"', body)
            self.assertIn("I prefer short status updates.", body)
            self.assertIn('status: "raw"', body)

    def test_missing_registry_is_a_clear_error_not_the_old_inbox_path(self):
        with tempfile.TemporaryDirectory() as td:
            vault = Path(td)
            (vault / "0. Inbox").mkdir()
            with self.assertRaisesRegex(capture_mod.CaptureError, "cannot read JDex registry"):
                capture_mod.capture(vault, kind="note", source="test-agent", text="A note.")
            self.assertFalse((vault / "0. Inbox" / "Raw").exists())

    def test_no_approved_intake_role_is_a_clear_error(self):
        with tempfile.TemporaryDirectory() as td:
            vault = Path(td)
            jdex_tree(vault, [dict(INTAKE_ROLE, state="proposed")])
            with self.assertRaisesRegex(capture_mod.CaptureError, "found 0"):
                capture_mod.capture(vault, kind="note", source="test-agent", text="A note.")

    def test_two_intake_roles_are_a_clear_error(self):
        with tempfile.TemporaryDirectory() as td:
            vault = Path(td)
            jdex_tree(vault, [INTAKE_ROLE, dict(INTAKE_ROLE, jd_id="00.02", label="Tasks")])
            with self.assertRaisesRegex(capture_mod.CaptureError, "found 2"):
                capture_mod.capture(vault, kind="note", source="test-agent", text="A note.")

    def test_intake_role_outside_the_management_area_is_rejected(self):
        with tempfile.TemporaryDirectory() as td:
            vault = Path(td)
            jdex_tree(vault, [dict(INTAKE_ROLE, jd_id="41.13")])
            with self.assertRaisesRegex(capture_mod.CaptureError, "management JD ID 00-09"):
                capture_mod.capture(vault, kind="note", source="test-agent", text="A note.")

    def test_rejects_credential_like_capture_by_default(self):
        with tempfile.TemporaryDirectory() as td:
            with self.assertRaises(capture_mod.CaptureError):
                capture_mod.capture(
                    Path(td),
                    kind="note",
                    source="test-agent",
                    text="My API key is abc123",
                )

    def test_rejects_empty_capture(self):
        with tempfile.TemporaryDirectory() as td:
            with self.assertRaises(capture_mod.CaptureError):
                capture_mod.capture(
                    Path(td),
                    kind="note",
                    source="test-agent",
                    text="   ",
                )


class ResolveVaultConfigTests(unittest.TestCase):
    """The config lookup honours PASTA_CONFIG like pasta_common::config_path."""

    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        root = Path(self._tmp.name)
        # HOME points at an empty directory so no test reads the real ~/.pasta.
        self.home = root / "home"
        self.home.mkdir()
        env = mock.patch.dict(os.environ, {"HOME": str(self.home)})
        env.start()
        self.addCleanup(env.stop)
        os.environ.pop("PASTA_CONFIG", None)
        os.environ.pop("PASTA_VAULT_PATH", None)

    def test_reads_the_vault_path_from_the_file_named_by_pasta_config(self):
        root = Path(self._tmp.name)
        config = root / "elsewhere" / "scratch.toml"
        config.parent.mkdir()
        config.write_text(f'[general]\nvault_path = "{root / "vault"}"\n', encoding="utf-8")
        os.environ["PASTA_CONFIG"] = str(config)

        self.assertEqual(capture_mod.resolve_vault(None), (root / "vault").resolve())

    def test_empty_pasta_config_falls_back_to_the_default_path(self):
        root = Path(self._tmp.name)
        (self.home / ".pasta").mkdir()
        (self.home / ".pasta" / "config.toml").write_text(
            f'[general]\nvault_path = "{root / "default-vault"}"\n', encoding="utf-8"
        )
        os.environ["PASTA_CONFIG"] = ""

        self.assertEqual(capture_mod.resolve_vault(None), (root / "default-vault").resolve())

    def test_missing_vault_error_names_the_file_from_pasta_config(self):
        config = Path(self._tmp.name) / "missing.toml"
        os.environ["PASTA_CONFIG"] = str(config)

        with self.assertRaises(capture_mod.CaptureError) as caught:
            capture_mod.resolve_vault(None)
        self.assertIn(str(config), str(caught.exception))
        self.assertNotIn("~/.pasta", str(caught.exception))


if __name__ == "__main__":
    unittest.main()
