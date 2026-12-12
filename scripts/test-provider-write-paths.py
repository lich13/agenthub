#!/usr/bin/env python3
"""Exercise provider mount rules, optionally inside a real systemd namespace."""
import argparse
import importlib.util
import json
from pathlib import Path
import shlex
import subprocess
import sys
import tempfile
import unittest

sys.dont_write_bytecode = True
parser = argparse.ArgumentParser()
parser.add_argument("--module", type=Path, default=Path(__file__).resolve().parents[1] / "deploy/agenthub-webd/provider-session-write-paths.py")
parser.add_argument("--systemd", action="store_true")
args = parser.parse_args()
spec = importlib.util.spec_from_file_location("provider_paths", args.module)
provider_paths = importlib.util.module_from_spec(spec)
spec.loader.exec_module(provider_paths)


class ProviderWritePathsTests(unittest.TestCase):
    def test_default_roots_are_in_the_base_unit(self):
        self.assertEqual(provider_paths.render({}), "")
        self.assertEqual(provider_paths.render({"GROK_HOME": "/root/.grok", "CLAUDE_CONFIG_DIR": "/root/.claude", "ANTIGRAVITY_HOME": "/root/.gemini/antigravity", "ANTIGRAVITY_CLI_HOME": "/root/.gemini/antigravity-cli"}), "")
        self.assertEqual(provider_paths.render({"CODEX_HOME": "auto"}, {"codex": {"home": "auto"}}), "")
        unit = (args.module.parent / "systemd.service").read_text()
        self.assertIn("-/root/.gemini/antigravity -/root/.gemini/antigravity-cli -/root/.gemini/config ", unit)
        self.assertIn("-/root/.gemini/antigravity-cli/settings.json", unit)
        # Managed hooks: Claude's settings and Antigravity's hooks.json are
        # replaceable; the rest of Antigravity's configuration stays read-only.
        self.assertIn("-/root/.gemini/config/config.json -/root/.gemini/config/mcp_config.json ", unit)
        self.assertNotIn("-/root/.claude/settings.json", unit)
        self.assertIn(Path("/root/.gemini/config"), provider_paths.DEFAULT_ROOTS)
        self.assertNotIn("settings.json", provider_paths.PROTECTED_FILES["CLAUDE_CONFIG_DIR"])

    def test_dsh_only_grants_sessions_and_storages_including_missing_directories(self):
        self.assertEqual(provider_paths.render({"DSH_HOME": "/root/.dsh"}), "")
        output = provider_paths.render({"DSH_HOME": "/srv/missing-fixture-dsh"})
        self.assertEqual(output, '[Service]\nReadWritePaths="-/srv/missing-fixture-dsh/sessions"\nReadWritePaths="-/srv/missing-fixture-dsh/storages"\n')
        unit = (args.module.parent / "systemd.service").read_text()
        self.assertIn("-/root/.dsh/sessions -/root/.dsh/storages", unit)
        self.assertNotIn("-/root/.dsh ", unit)
        for path in provider_paths.DEFAULT_ROOTS:
            if "/.dsh/" in str(path):
                self.assertIn("-" + str(path), unit)

    def test_pi_only_grants_sessions_and_extensions_including_missing_directories(self):
        self.assertEqual(provider_paths.render({"PI_CODING_AGENT_DIR": "/root/.pi/agent"}), "")
        self.assertEqual(provider_paths.render({"PI_CODING_AGENT_SESSION_DIR": "/root/.pi/agent/sessions"}), "")
        output = provider_paths.render({"PI_CODING_AGENT_DIR": "/srv/missing-fixture-pi"})
        self.assertEqual(output, '[Service]\nReadWritePaths="-/srv/missing-fixture-pi/extensions"\nReadWritePaths="-/srv/missing-fixture-pi/sessions"\n')
        output = provider_paths.render({"PI_CODING_AGENT_SESSION_DIR": "/srv/missing-fixture-pi-sessions"})
        self.assertEqual(output, '[Service]\nReadWritePaths="-/srv/missing-fixture-pi-sessions"\n')
        # A relocated session directory keeps the default extension directory of the base unit.
        output = provider_paths.render({"PI_CODING_AGENT_DIR": "/root/.pi/agent", "PI_CODING_AGENT_SESSION_DIR": "/srv/missing-fixture-pi-sessions"})
        self.assertEqual(output, '[Service]\nReadWritePaths="-/srv/missing-fixture-pi-sessions"\n')
        # The session directory replaces <agent dir>/sessions, so only the extensions stay derived.
        values = {"PI_CODING_AGENT_DIR": "/srv/missing-fixture-pi", "PI_CODING_AGENT_SESSION_DIR": "/srv/missing-fixture-pi-sessions"}
        self.assertEqual(sorted(provider_paths.custom_session_roots(values)), sorted([Path("/srv/missing-fixture-pi/extensions"), Path("/srv/missing-fixture-pi-sessions")]))
        unit = (args.module.parent / "systemd.service").read_text()
        self.assertIn("-/root/.pi/agent/sessions -/root/.pi/agent/extensions", unit)
        self.assertNotIn("-/root/.pi ", unit)
        self.assertNotIn("-/root/.pi/agent ", unit)
        for path in provider_paths.DEFAULT_ROOTS:
            if "/.pi/" in str(path):
                self.assertIn("-" + str(path), unit)

    def test_pi_rejects_broad_and_symlinked_directories(self):
        for key in ("PI_CODING_AGENT_DIR", "PI_CODING_AGENT_SESSION_DIR"):
            for root in ["/", "/root", "/home", "/srv/../etc", "relative", "", "/srv/fixture\npi"]:
                with self.assertRaises(ValueError):
                    provider_paths.render({key: root})
        with tempfile.TemporaryDirectory() as temporary:
            # Resolved first so only the links created below can fail the check.
            root = Path(temporary).resolve()
            agent = root / "agent"
            agent.mkdir()
            self.assertIn(f'ReadWritePaths="-{agent}/sessions"\n', provider_paths.render({"PI_CODING_AGENT_DIR": str(agent)}))
            link = root / "link"
            link.symlink_to(agent)
            for key in ("PI_CODING_AGENT_DIR", "PI_CODING_AGENT_SESSION_DIR"):
                with self.assertRaises(ValueError):
                    provider_paths.render({key: str(link)})
            (agent / "extensions").symlink_to(root / "elsewhere")
            with self.assertRaises(ValueError):
                provider_paths.render({"PI_CODING_AGENT_DIR": str(agent)})

    def test_custom_roots_cover_indexes_and_protect_settings(self):
        values = {
            "GROK_HOME": "/srv/fixture-grok",
            "CLAUDE_CONFIG_DIR": "/srv/fixture-claude",
            "CODEX_HOME": "/srv/fixture-codex",
            "ANTIGRAVITY_HOME": "/srv/fixture-antigravity",
            "ANTIGRAVITY_CLI_HOME": "/srv/fixture-antigravity-cli",
        }
        output = provider_paths.render(values, {"codex": {"home": "/srv/configured-codex"}})
        for value in [*values.values(), "/srv/configured-codex"]:
            self.assertIn(f'ReadWritePaths="-{value}"\n', output)
        for key, names in provider_paths.PROTECTED_FILES.items():
            for name in names:
                self.assertIn(f'ReadOnlyPaths="-{values[key]}/{name}"\n', output)
        self.assertNotIn('ReadOnlyPaths="-/srv/fixture-claude/settings.json"', output)
        self.assertNotIn("/sessions\"", output)
        self.assertNotIn("/projects\"", output)

    def test_config_changes_regenerate_the_dropin_and_missing_roots_are_optional(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            env = root / "env"
            config = root / "config.toml"
            output = root / "paths.conf"
            env.write_text('CLAUDE_CONFIG_DIR="/srv/missing fixture"\nUNRELATED_KEY=ignored\n')
            config.write_text('[codex]\nhome="/srv/old-codex"\n')
            command = [sys.executable, str(args.module), str(env), str(config), str(output)]
            subprocess.run(command, check=True, capture_output=True)
            self.assertIn('ReadWritePaths="-/srv/missing fixture"', output.read_text())
            config.write_text('[codex]\nhome="/srv/new-codex"\n')
            subprocess.run(command, check=True, capture_output=True)
            self.assertNotIn("old-codex", output.read_text())
            self.assertIn("new-codex", output.read_text())

    def test_root_validation_and_systemd_literal_escaping(self):
        for root in ["/", "/root", "/srv/../home", "relative", "auto", "", "/srv/fixture\nroot"]:
            with self.assertRaises(ValueError):
                provider_paths.render({"GROK_HOME": root})
        self.assertIn("fixture%%name", provider_paths.render({"GROK_HOME": "/srv/fixture%name"}))
        with tempfile.TemporaryDirectory() as temporary:
            link = Path(temporary) / "link"
            link.symlink_to(Path(temporary) / "missing")
            with self.assertRaises(ValueError):
                provider_paths.render({"CLAUDE_CONFIG_DIR": str(link)})


def systemd_fixture():
    # Every write belongs to this temporary fixture, never a native provider.
    with tempfile.TemporaryDirectory(prefix="agenthub-provider-test-", dir=Path.home()) as temporary:
        root = Path(temporary)
        values = {
            "GROK_HOME": str(root / "grok"),
            "CLAUDE_CONFIG_DIR": str(root / "claude"),
            "CODEX_HOME": str(root / "codex"),
            "ANTIGRAVITY_CLI_HOME": str(root / "antigravity-cli"),
        }
        # Antigravity's hook configuration has a fixed place in the base unit;
        # the fixture mirrors those entries onto its own directory.
        unit = (args.module.parent / "systemd.service").read_text()
        gemini_config = str(root / "gemini-config")
        gemini_entries = {"ReadWritePaths": [], "ReadOnlyPaths": []}
        for line in unit.splitlines():
            key, _, entries = line.partition("=")
            if key in gemini_entries:
                gemini_entries[key] = [entry.replace("-/root/.gemini/config", "-" + gemini_config, 1) for entry in entries.split() if entry.startswith("-/root/.gemini/config")]
        roots = {**values, "GEMINI_CONFIG": gemini_config}
        protected = {**provider_paths.PROTECTED_FILES, "GEMINI_CONFIG": [Path(entry).name for entry in gemini_entries["ReadOnlyPaths"]]}
        # The managed hook files each provider reads; the service replaces them atomically.
        writable = {"CLAUDE_CONFIG_DIR": ["settings.json"], "GROK_HOME": ["hooks/agenthub.json"], "GEMINI_CONFIG": ["hooks.json"]}
        for key, value in roots.items():
            directory = Path(value)
            directory.mkdir()
            (directory / "sessions").mkdir()
            (directory / "projects").mkdir()
            (directory / "active_sessions.json").write_text('[{"id":"selected"},{"id":"retained"}]\n')
            (directory / "history.jsonl").write_text('{"id":"selected"}\n{"id":"retained"}\n')
            for name in protected.get(key, ()):
                (directory / name).write_text("protected fixture\n")
        (root / "claude" / "settings.json").write_text('{"theme":"fixture"}\n')
        worker = root / "worker.py"
        worker.write_text('''import errno, json, os, sys
from pathlib import Path
roots=json.loads(sys.argv[1]); protected=json.loads(sys.argv[2]); legacy=sys.argv[3]=='legacy'; writable=json.loads(sys.argv[4])
for key, value in roots.items():
    root=Path(value)
    index=root/'active_sessions.json'
    temporary=root/'.agenthub-index-fixture'
    try:
        temporary.write_text(json.dumps([row for row in json.loads(index.read_text()) if row['id']!='selected']))
        os.replace(temporary,index)
    except OSError as error:
        assert legacy and key!='CODEX_HOME' and error.errno==errno.EROFS, (key,error)
        continue
    assert not legacy or key=='CODEX_HOME'
    assert json.loads(index.read_text())==[{'id':'retained'}]
    history=root/'history.jsonl'
    temporary.write_text(''.join(line for line in history.read_text().splitlines(keepends=True) if json.loads(line)['id']!='selected'))
    os.replace(temporary,history)
    assert history.read_text()=='{"id":"retained"}\\n'
    session=root/'sessions'/'selected'; session.mkdir(); (session/'fixture').write_text('fixture')
    (session/'fixture').unlink(); session.rmdir()
    for name in protected.get(key,[]):
        path=root/name
        try: path.write_text('unexpected')
        except OSError as error: assert error.errno==errno.EROFS
        else: raise AssertionError('protected file became writable')
        temporary.write_text('unexpected')
        try: os.replace(temporary,path)
        except OSError as error: assert error.errno in (errno.EROFS,errno.EBUSY)
        else: raise AssertionError('protected file was replaced')
        temporary.unlink()
    for name in writable.get(key,[]):
        path=root/name
        path.parent.mkdir(exist_ok=True)
        temporary.write_text('{"hooks":{}}')
        os.replace(temporary,path)
        assert path.read_text()=='{"hooks":{}}', (key,name)
print('namespace '+sys.argv[3]+': ok')
''')
        for legacy in (True, False):
            writes = [value + ("/sessions" if legacy and key != "CODEX_HOME" else "") for key, value in roots.items()]
            properties = ["ProtectSystem=full", "ProtectHome=read-only", "NoNewPrivileges=true", "PrivateTmp=true",
                          "ReadWritePaths=" + " ".join([*writes, "-" + str(root / "absent-provider")])]
            if not legacy:
                generated = {"ReadWritePaths": [], "ReadOnlyPaths": []}
                for line in provider_paths.render(values).splitlines()[1:]:
                    key, value = line.split("=", 1)
                    generated[key].extend(shlex.split(value))
                for key, entries in gemini_entries.items():
                    generated[key].extend(entries)
                properties = properties[:-1] + [key + "=" + " ".join(paths) for key, paths in generated.items()]
                properties[4] += " -" + str(root / "absent-provider")
            command = ["systemd-run", "--quiet", "--wait", "--pipe", "--collect", *["--property=" + value for value in properties], sys.executable, str(worker), json.dumps(roots), json.dumps(protected), "legacy" if legacy else "fixed", json.dumps(writable)]
            completed = subprocess.run(command, capture_output=True, text=True)
            if completed.returncode:
                raise RuntimeError(completed.stderr + completed.stdout)
            print(completed.stdout.strip())


if __name__ == "__main__":
    if args.systemd:
        systemd_fixture()
    else:
        unittest.main(argv=[sys.argv[0]])
