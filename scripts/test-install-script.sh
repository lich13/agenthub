#!/usr/bin/env bash
set -Eeuo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." >/dev/null 2>&1 && pwd -P)"
cd "${ROOT}"

required=(
  deploy/agenthub-webd/install.sh
  deploy/agenthub-webd/update.sh
  deploy/agenthub-webd/systemd.service
  deploy/agenthub-webd/systemd@.service
  scripts/package-macos-swift-arm64.sh
  scripts/package-webd-linux-x86_64.sh
  scripts/sign-minisign-archive.py
  scripts/deploy-cloud.sh
  scripts/ci-code-tree-hash.sh
  scripts/test-ci-code-tree-hash.sh
  macos/Package.swift
  macos/Resources/icon.icns
  contracts/agenthub-contract.json
  contracts/agenthub-contract.schema.json
  docs/ARCHITECTURE.md
  docs/cloud-deploy-runbook.md
  docs/progress/MASTER.md
)
for path in "${required[@]}"; do
  [[ -f "${ROOT}/${path}" ]] || { echo "missing required file: ${path}" >&2; exit 1; }
done
python3 - "${ROOT}" <<'PY'
from pathlib import Path
import re, subprocess, sys, tomllib

root = Path(sys.argv[1])
version = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))["workspace"]["package"]["version"]
if not re.fullmatch(r"\d+\.\d+\.\d+", version):
    raise SystemExit("Cargo workspace version is not semantic versioning")

swift_tokens = (root / "macos/Sources/AgentHubCore/DesignSystem/DesignTokens.swift").read_text(encoding="utf-8")
if re.findall(r'\bfallbackAppVersion(?:\s*:\s*String)?\s*=\s*"([^"]+)"', swift_tokens) != [version]:
    raise SystemExit("Swift fallbackAppVersion mismatch")

pkg_script = (root / "scripts/package-macos-swift-arm64.sh").read_text(encoding="utf-8")
for marker in ["com.lich13.agenthub", "AgentHub-${VERSION}-darwin-arm64.dmg", "agenthub-darwin-arm64.tar.gz"]:
    if marker not in pkg_script:
        raise SystemExit(f"macOS packaging script missing marker: {marker}")

unit = (root / "deploy/agenthub-webd/systemd.service").read_text(encoding="utf-8")
for boundary in ["Environment=GROK_LEADER_SOCKET=/var/lib/agenthub-webd/grok-leader.sock", "ProtectHome=read-only", "ProtectSystem=full", "PrivateTmp=true"]:
    if boundary not in unit:
        raise SystemExit("native Grok runtime isolation boundary missing")
write_paths = next(line for line in unit.splitlines() if line.startswith("ReadWritePaths="))
read_paths = next(line for line in unit.splitlines() if line.startswith("ReadOnlyPaths="))
for provider in (".grok", ".claude", ".gemini/antigravity", ".gemini/antigravity-cli", ".gemini/config"):
    if f"-/root/{provider} " not in write_paths:
        raise SystemExit("provider data root must support atomic shared-index replacement")
# Managed hooks replace Claude's settings.json and Antigravity's hooks.json;
# Antigravity's own configuration beside them stays read-only.
if "-/root/.claude/settings.json" in read_paths:
    raise SystemExit("Claude settings must stay replaceable for managed hooks")
for name in ("config.json", "mcp_config.json"):
    if f"-/root/.gemini/config/{name}" not in read_paths:
        raise SystemExit("Antigravity configuration protection missing")
import importlib.util
sys.dont_write_bytecode = True
spec = importlib.util.spec_from_file_location("provider_paths", root / "deploy/agenthub-webd/provider-session-write-paths.py")
provider_paths = importlib.util.module_from_spec(spec)
spec.loader.exec_module(provider_paths)
for key, provider in (("GROK_HOME", ".grok"), ("CLAUDE_CONFIG_DIR", ".claude"), ("ANTIGRAVITY_CLI_HOME", ".gemini/antigravity-cli")):
    for name in provider_paths.PROTECTED_FILES[key]:
        if f"-/root/{provider}/{name}" not in read_paths:
            raise SystemExit("provider settings or credential protection missing")
if provider_paths.custom_session_roots({"CLAUDE_CONFIG_DIR": "/srv/example-claude"}) != [Path("/srv/example-claude")]:
    raise SystemExit("custom Claude data-root whitelist missing")
if provider_paths.render({"CLAUDE_CONFIG_DIR": "/root/.claude"}):
    raise SystemExit("default Claude root must use optional unit entry")
# Pi keeps credentials beside its sessions: only the two managed directories are writable.
for directory in ("sessions", "extensions"):
    if f"-/root/.pi/agent/{directory} " not in write_paths:
        raise SystemExit("Pi session and extension directories must be writable")
if any(entry in ("-/root/.pi", "-/root/.pi/agent") for entry in write_paths.split("=", 1)[1].split()) or ".pi" in read_paths:
    raise SystemExit("Pi agent directory must stay read-only outside its sessions and extensions")
if provider_paths.custom_session_roots({"PI_CODING_AGENT_DIR": "/srv/fixture-pi"}) != [Path("/srv/fixture-pi/extensions"), Path("/srv/fixture-pi/sessions")]:
    raise SystemExit("custom Pi agent directory whitelist missing")
if provider_paths.custom_session_roots({"PI_CODING_AGENT_SESSION_DIR": "/srv/fixture-pi-sessions"}) != [Path("/srv/fixture-pi-sessions")]:
    raise SystemExit("custom Pi session directory whitelist missing")
if provider_paths.render({"PI_CODING_AGENT_DIR": "/root/.pi/agent", "PI_CODING_AGENT_SESSION_DIR": "/root/.pi/agent/sessions"}):
    raise SystemExit("default Pi directories must use optional unit entries")

# One instance per account: the template mirrors the main unit inside that account only.
template = (root / "deploy/agenthub-webd/systemd@.service").read_text(encoding="utf-8").splitlines()
for key in ("Type", "RuntimeDirectoryMode", "UMask", "Restart", "RestartSec", "NoNewPrivileges", "PrivateTmp", "ProtectSystem", "ProtectHome"):
    expected = [line for line in unit.splitlines() if line.startswith(key + "=")]
    if len(expected) != 1 or [line for line in template if line.startswith(key + "=")] != expected:
        raise SystemExit(f"instance template isolation differs from the main unit: {key}")
for setting in [
    "User=%i",
    "RuntimeDirectory=agenthub-webd-%i",
    "Environment=HOME=/home/%i",
    "Environment=GROK_LEADER_SOCKET=/var/lib/agenthub-webd-%i/grok-leader.sock",
    "EnvironmentFile=-/etc/agenthub-webd-%i/env",
    "ExecStart=/usr/local/bin/agenthub-webd --config /etc/agenthub-webd-%i/config.toml serve",
    "WorkingDirectory=/var/lib/agenthub-webd-%i",
    "StandardOutput=append:/var/log/agenthub-webd-%i/webd.log",
    "StandardError=append:/var/log/agenthub-webd-%i/webd.log",
]:
    if template.count(setting) != 1:
        raise SystemExit(f"instance template setting missing: {setting}")
if any(line.startswith(("Group=", "BindPaths=", "BindReadOnlyPaths=")) for line in template):
    raise SystemExit("instance template must use the account's primary group and its own runtime directory")
instance_dirs = {f"{parent}/agenthub-webd-%i" for parent in ("/etc", "/var/lib", "/var/log")}
for key, main_paths in (("ReadWritePaths", write_paths), ("ReadOnlyPaths", read_paths)):
    lines = [line for line in template if line.startswith(key + "=")]
    if len(lines) != 1:
        raise SystemExit(f"instance template must set {key} once")
    entries = lines[0].split("=", 1)[1].split()
    if any(not (entry.startswith("-/home/%i/") or entry in instance_dirs) for entry in entries):
        raise SystemExit(f"instance template {key} leaves its own account")
    mirrored = []
    for entry in main_paths.split("=", 1)[1].split():
        if entry.startswith("-/root/"):
            mirrored.append("-/home/%i/" + entry.removeprefix("-/root/"))
        elif not entry.startswith("-/home/"):
            mirrored.append(entry + "-%i")
    if entries != mirrored:
        raise SystemExit(f"instance template {key} differs from the main unit")
if any("/root" in line or "/home/ubuntu" in line or re.search(r"/(?:etc|var/lib|var/log|run)/agenthub-webd(?!-%i)", line) for line in template):
    raise SystemExit("instance template must not reference another account or the main instance")

update = (root / "deploy/agenthub-webd/update.sh").read_text(encoding="utf-8")
for marker in ["systemd-run", "ProtectSystem=off", "ProtectHome=off", "--no-enable", "systemctl restart agenthub-webd", "systemctl try-restart 'agenthub-webd@*.service'"]:
    if marker not in update:
        raise SystemExit(f"server updater missing isolated restart marker: {marker}")

if "pub const API_VERSION: u32 = 2;" not in (root / "crates/agenthub-core/src/services/system.rs").read_text(encoding="utf-8"):
    raise SystemExit("preview-bound cleanup requires API protocol 2")
notes = subprocess.check_output([sys.executable, str(root / "scripts/release-notes.py"), version], text=True)
for title in ["版本概览", "兼容性与迁移", "支持平台与资产", "升级提示"]:
    if f"## {title}" not in notes:
        raise SystemExit("release notes are missing a required Chinese section")
if "## 功能调整" not in notes and "## 问题修复" not in notes:
    raise SystemExit("release notes must include at least one of 功能调整 or 问题修复")
unregistered = subprocess.run([sys.executable, str(root / "scripts/release-notes.py"), "9.9.9"], capture_output=True, text=True)
if unregistered.returncode == 0:
    raise SystemExit("release-notes.py must reject unregistered >= 2.0.1 versions")

print(f"AgentHub {version} install/release boundary checks: ok")
PY

shellcheck deploy/agenthub-webd/bootstrap.sh deploy/agenthub-webd/install.sh deploy/agenthub-webd/update.sh scripts/deploy-cloud.sh scripts/package-macos-swift-arm64.sh scripts/package-webd-linux-x86_64.sh scripts/ci-code-tree-hash.sh scripts/test-ci-code-tree-hash.sh
bash scripts/test-ci-code-tree-hash.sh
python3 scripts/test-install-safety.py
python3 scripts/test-provider-write-paths.py
python3 scripts/test-install-signatures.py
node --test scripts/test-security-audit.mjs
node scripts/check-wire-types.mjs
node --test scripts/test-wire-types.mjs
node scripts/check-parity-vectors.mjs
python3 scripts/check-workspaces.py
python3 scripts/test-check-workspaces.py
python3 scripts/check-versions.py
python3 scripts/test-check-versions.py
python3 scripts/test-privacy-check.py
python3 scripts/privacy-check.py --git-objects
