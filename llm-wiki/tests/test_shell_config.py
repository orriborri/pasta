import os
import subprocess
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).parent.parent.parent
INSTALL_SKILLS = REPO / "agent" / "install-skills.sh"
RUN_UPKEEP = REPO / "llm-wiki" / "run-upkeep.sh"


def write_config(path: Path, vault: Path | None) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    body = "[general]\n"
    if vault is not None:
        body += f'vault_path = "{vault}"\n'
    path.write_text(body, encoding="utf-8")
    return path


def base_env(home: Path, pasta_config: str | None) -> dict:
    env = {
        k: v
        for k, v in os.environ.items()
        if k not in ("PASTA_CONFIG", "PASTA_VAULT_PATH", "WIKI_MCP_CONFIG")
    }
    env["HOME"] = str(home)
    if pasta_config is not None:
        env["PASTA_CONFIG"] = pasta_config
    return env


class InstallSkillsConfigTests(unittest.TestCase):
    def setUp(self):
        self._td = tempfile.TemporaryDirectory()
        self.root = Path(self._td.name)
        self.home = self.root / "home"
        self.vault_a = self.root / "vault-a"
        self.vault_b = self.root / "vault-b"
        self.vault_a.mkdir()
        self.vault_b.mkdir()
        write_config(self.home / ".pasta" / "config.toml", self.vault_b)

    def tearDown(self):
        self._td.cleanup()

    def run_install(self, pasta_config: str | None):
        return subprocess.run(
            ["bash", str(INSTALL_SKILLS), "--vault"],
            env=base_env(self.home, pasta_config),
            capture_output=True,
            text=True,
        )

    def installed_in(self, vault: Path) -> bool:
        return (vault / ".claude" / "skills" / "llm-wiki").is_dir()

    def test_installs_into_the_vault_named_by_pasta_config(self):
        config = write_config(self.root / "elsewhere" / "pasta.toml", self.vault_a)
        result = self.run_install(str(config))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(self.installed_in(self.vault_a))
        self.assertFalse(self.installed_in(self.vault_b))

    def test_falls_back_to_home_config_when_pasta_config_is_unset(self):
        result = self.run_install(None)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(self.installed_in(self.vault_b))
        self.assertFalse(self.installed_in(self.vault_a))

    def test_falls_back_to_home_config_when_pasta_config_is_empty(self):
        result = self.run_install("")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(self.installed_in(self.vault_b))
        self.assertFalse(self.installed_in(self.vault_a))

    def test_does_not_expand_tilde_in_pasta_config(self):
        write_config(self.home / "pasta.toml", self.vault_a)
        result = self.run_install("~/pasta.toml")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("~/pasta.toml", result.stderr)
        self.assertFalse(self.installed_in(self.vault_a))
        self.assertFalse(self.installed_in(self.vault_b))

    def test_error_names_the_pasta_config_file_it_could_not_read(self):
        missing = self.root / "missing" / "pasta.toml"
        result = self.run_install(str(missing))
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(str(missing), result.stderr)
        self.assertNotIn(".pasta/config.toml", result.stderr)

    def test_error_names_the_pasta_config_file_without_vault_path(self):
        config = write_config(self.root / "no-vault.toml", None)
        result = self.run_install(str(config))
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(str(config), result.stderr)

    def test_error_names_the_pasta_config_file_that_is_not_valid_toml(self):
        config = self.root / "bad.toml"
        config.write_text("[general\nvault_path = ", encoding="utf-8")
        result = self.run_install(str(config))
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(str(config), result.stderr)
        self.assertNotIn("Traceback", result.stderr)

    def test_error_names_the_pasta_config_file_with_a_non_string_vault_path(self):
        config = self.root / "int.toml"
        config.write_text("[general]\nvault_path = 3\n", encoding="utf-8")
        result = self.run_install(str(config))
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(str(config), result.stderr)
        self.assertNotIn("Traceback", result.stderr)

    def test_installs_when_config_and_vault_paths_contain_spaces(self):
        vault = self.root / "my vault"
        vault.mkdir()
        config = write_config(self.root / "my config" / "pasta.toml", vault)
        result = self.run_install(str(config))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(self.installed_in(vault))


class RunUpkeepConfigTests(unittest.TestCase):
    def setUp(self):
        self._td = tempfile.TemporaryDirectory()
        self.root = Path(self._td.name)
        self.home = self.root / "home"
        self.vault_a = self.root / "vault-a"
        self.vault_b = self.root / "vault-b"
        self.vault_a.mkdir()
        self.vault_b.mkdir()
        write_config(self.home / ".pasta" / "config.toml", self.vault_b)

        # A fake `claude` that records the directory the upkeep pass ran in.
        self.fakebin = self.root / "fakebin"
        self.fakebin.mkdir()
        self.ran_in = self.root / "ran-in.txt"
        claude = self.fakebin / "claude"
        self.args = self.root / "claude-args.txt"
        claude.write_text(
            '#!/bin/sh\npwd > "$FAKE_CLAUDE_OUT"\nprintf "%s\\n" "$@" > "$FAKE_CLAUDE_ARGS"\n',
            encoding="utf-8",
        )
        claude.chmod(0o755)

    def tearDown(self):
        self._td.cleanup()

    def run_upkeep(
        self,
        pasta_config: str | None,
        vault_path: str | None = None,
        mcp_config: str | None = None,
    ):
        env = base_env(self.home, pasta_config)
        if mcp_config is not None:
            env["WIKI_MCP_CONFIG"] = mcp_config
        env["FAKE_CLAUDE_ARGS"] = str(self.args)
        if vault_path is not None:
            env["PASTA_VAULT_PATH"] = vault_path
        env["PATH"] = f"{self.fakebin}{os.pathsep}{env.get('PATH', '')}"
        env["FAKE_CLAUDE_OUT"] = str(self.ran_in)
        env["XDG_RUNTIME_DIR"] = str(self.root / "runtime")
        env["XDG_STATE_HOME"] = str(self.root / "state")
        (self.root / "runtime").mkdir(exist_ok=True)
        return subprocess.run(
            ["bash", str(RUN_UPKEEP)],
            env=env,
            capture_output=True,
            text=True,
        )

    def test_runs_the_upkeep_pass_in_the_vault_named_by_pasta_config(self):
        config = write_config(self.root / "elsewhere" / "pasta.toml", self.vault_a)
        result = self.run_upkeep(str(config))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(Path(self.ran_in.read_text().strip()).resolve(), self.vault_a.resolve())

    def test_falls_back_to_home_config_when_pasta_config_is_unset(self):
        result = self.run_upkeep(None)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(Path(self.ran_in.read_text().strip()).resolve(), self.vault_b.resolve())

    def test_falls_back_to_home_config_when_pasta_config_is_empty(self):
        result = self.run_upkeep("")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(Path(self.ran_in.read_text().strip()).resolve(), self.vault_b.resolve())

    def test_error_names_the_pasta_config_file_it_could_not_read(self):
        missing = self.root / "missing" / "pasta.toml"
        result = self.run_upkeep(str(missing))
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(str(missing), result.stderr)
        self.assertFalse(self.ran_in.exists())

    def test_error_names_the_pasta_config_file_without_vault_path(self):
        config = write_config(self.root / "no-vault.toml", None)
        result = self.run_upkeep(str(config))
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(str(config), result.stderr)
        self.assertFalse(self.ran_in.exists())

    def test_error_names_the_pasta_config_file_that_is_not_valid_toml(self):
        config = self.root / "bad.toml"
        config.write_text("[general\nvault_path = ", encoding="utf-8")
        result = self.run_upkeep(str(config))
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(str(config), result.stderr)
        self.assertNotIn("Traceback", result.stderr)
        self.assertFalse(self.ran_in.exists())

    def test_runs_in_the_vault_when_config_and_vault_paths_contain_spaces(self):
        vault = self.root / "my vault"
        vault.mkdir()
        config = write_config(self.root / "my config" / "pasta.toml", vault)
        result = self.run_upkeep(str(config))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(Path(self.ran_in.read_text().strip()).resolve(), vault.resolve())

    def test_pasta_vault_path_wins_over_pasta_config(self):
        config = write_config(self.root / "elsewhere" / "pasta.toml", self.vault_a)
        env_vault = self.vault_b
        result = self.run_upkeep(str(config), vault_path=str(env_vault))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(Path(self.ran_in.read_text().strip()).resolve(), env_vault.resolve())

    def test_wiki_mcp_config_is_passed_to_the_agent(self):
        result = self.run_upkeep(None, mcp_config="/opt/pasta/wiki-mcp.json")
        self.assertEqual(result.returncode, 0, result.stderr)
        args = self.args.read_text().splitlines()
        self.assertIn("--mcp-config", args)
        self.assertEqual(args[args.index("--mcp-config") + 1], "/opt/pasta/wiki-mcp.json")

    def test_no_mcp_config_flag_without_wiki_mcp_config(self):
        result = self.run_upkeep(None)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotIn("--mcp-config", self.args.read_text().splitlines())


if __name__ == "__main__":
    unittest.main()
