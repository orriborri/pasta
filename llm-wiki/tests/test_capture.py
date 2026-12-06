import importlib.util
import json
import tempfile
import unittest
from pathlib import Path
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


if __name__ == "__main__":
    unittest.main()
