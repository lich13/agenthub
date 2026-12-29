#!/usr/bin/env bash
set -Eeuo pipefail

APP_NAME="agenthub-webd"
BIN_NAME="agenthub-webd"
SERVICE_NAME="agenthub-webd"
INSTALL_BIN="/usr/local/bin/${BIN_NAME}"
SHARE_DIR="/usr/share/${APP_NAME}"
CONFIG_DIR="/etc/${APP_NAME}"
CONFIG_FILE="${CONFIG_DIR}/config.toml"
ENV_FILE="${CONFIG_DIR}/env"
DATA_DIR="/var/lib/${APP_NAME}"
LOG_DIR="/var/log/${APP_NAME}"
BACKUP_DIR="${DATA_DIR}/backups"
SYSTEMD_DIR="/etc/systemd/system"
SYSTEMD_UNIT="${SYSTEMD_DIR}/${SERVICE_NAME}.service"
SYSTEMD_TEMPLATE_UNIT="${SYSTEMD_DIR}/${SERVICE_NAME}@.service"
SYSTEMD_DROPIN_DIR="${SYSTEMD_DIR}/${SERVICE_NAME}.service.d"
PROVIDER_PATHS_DROPIN_NAME="20-provider-session-paths.conf"
UPDATE_BIN="/usr/local/bin/${APP_NAME}-update"
HEALTH_ATTEMPTS=30

ARCHIVE_PATH=""
BINARY_PATH=""
FORCE_CONFIG=0
ENABLE_SERVICE=1
CHECK_ONLY=0
# Account of the main service: --user, else the installed unit's User=, else root.
SERVICE_USER=""
SERVICE_UID=0
SERVICE_GID=0
SERVICE_GROUP="root"
SERVICE_HOME="/root"
# Accounts whose per-account template instance was active when the installation began.
ACTIVE_INSTANCES=()

usage() {
  cat <<'USAGE'
Install AgentHub SSH service.

Usage:
  sudo install.sh --archive ./agenthub-webd-linux-x86_64.tar.gz
  sudo install.sh --binary ./target/release/agenthub-webd
  install.sh --check

Options:
  --archive PATH       Install release tarball.
  --binary PATH        Install local binary without packaged deployment tools.
  --user NAME          Run the main service as this existing account.
                       Default: the installed unit's account, else root.
  --force-config       Replace existing config.toml.
  --no-enable          Do not enable/start service.
  --check              Validate archive layout when run from extracted deploy/.
  -h, --help           Show help.
USAGE
}

log() { printf '[%s] %s\n' "${APP_NAME}" "$*"; }
die() { printf '[%s] ERROR: %s\n' "${APP_NAME}" "$*" >&2; exit 1; }

script_dir() {
  cd -- "$(dirname -- "${BASH_SOURCE[0]}")" >/dev/null 2>&1 && pwd -P
}

archive_root_from_deploy() {
  cd -- "$(script_dir)/.." >/dev/null 2>&1 && pwd -P
}

check_layout() {
  local root
  root="$(archive_root_from_deploy)"
  [[ -x "${root}/bin/${BIN_NAME}" ]] || die "archive missing executable bin/${BIN_NAME}"
  [[ -f "${root}/deploy/updater.pub" ]] || die "archive missing updater public key"
  [[ -f "${root}/deploy/install-safety.py" ]] || die "archive missing installer validator"
  [[ -f "${root}/deploy/install.sh" ]] || die "archive missing deploy/install.sh"
  [[ -f "${root}/deploy/update.sh" ]] || die "archive missing deploy/update.sh"
  [[ -f "${root}/deploy/systemd.service" ]] || die "archive missing deploy/systemd.service"
  [[ -f "${root}/deploy/systemd@.service" ]] || die "archive missing deploy/systemd@.service"
  [[ -f "${root}/deploy/provider-session-write-paths.py" ]] || die "archive missing deploy/provider-session-write-paths.py"
  [[ "$("${root}/bin/${BIN_NAME}" --version)" =~ ^agenthub-webd\ [0-9]+\.[0-9]+\.[0-9]+ ]] || die "archive binary reports no version"
  echo "agenthub-webd archive layout ok"
}

parse_args() {
  while [[ $# -gt 0 ]]; do
    case "$1" in
      --archive|--binary|--user)
        [[ $# -ge 2 && -n "$2" && "$2" != --* ]] || die "option requires a value"
        case "$1" in
      --archive) ARCHIVE_PATH="${2:-}"; shift 2 ;;
      --binary) BINARY_PATH="${2:-}"; shift 2 ;;
      --user) SERVICE_USER="${2:-}"; shift 2 ;;
        esac ;;
      --force-config) FORCE_CONFIG=1; shift ;;
      --no-enable) ENABLE_SERVICE=0; shift ;;
      --check) CHECK_ONLY=1; shift ;;
      -h|--help) usage; exit 0 ;;
      *) die "unknown argument: $1" ;;
    esac
  done
  if [[ "${CHECK_ONLY}" -eq 1 ]]; then
    return
  fi
  [[ -n "${ARCHIVE_PATH}" || -n "${BINARY_PATH}" ]] || die "pass --archive or --binary"

}

require_root() {
  [[ "${EUID}" -eq 0 ]] || die "run as root"
}

require_command() {
  command -v "$1" >/dev/null 2>&1 || die "required command not found: $1"
}

resolve_service_account() {
  local account="${SERVICE_USER}" entry
  if [[ -z "${account}" ]]; then
    # Includes drop-ins, so a service already moved to an account keeps it.
    account="$(systemctl show -p User --value "${SERVICE_NAME}.service" 2>/dev/null || true)"
  fi
  if [[ -z "${account}" || "${account}" == root ]]; then
    SERVICE_USER=root
    return
  fi
  entry="$(getent passwd "${account}")" || die "service account not found: ${account}"
  IFS=: read -r SERVICE_USER _ SERVICE_UID SERVICE_GID _ SERVICE_HOME _ <<<"${entry}"
  SERVICE_GROUP="$(getent group "${SERVICE_GID}" | cut -d: -f1 || true)"
  [[ -n "${SERVICE_GROUP}" ]] || die "service account has no primary group: ${SERVICE_USER}"
}

record_active_instances() {
  local unit
  while read -r unit _; do
    [[ -n "${unit}" ]] || continue
    [[ "${unit}" =~ ^${SERVICE_NAME}@([A-Za-z0-9_][A-Za-z0-9_.-]*)\.service$ ]] || die "unsupported service instance: ${unit}"
    ACTIVE_INSTANCES+=("${BASH_REMATCH[1]}")
  done < <(systemctl list-units --type=service --state=active --plain --no-legend --no-pager "${SERVICE_NAME}@*.service" 2>/dev/null || true)
  if [[ "${#ACTIVE_INSTANCES[@]}" -gt 0 && "${ENABLE_SERVICE}" -eq 1 ]]; then require_command runuser; fi
}

ensure_service_dir() {
  local mode="$1" directory
  shift
  for directory in "$@"; do
    [[ -d "${directory}" ]] || install -d -m "${mode}" "${directory}"
  done
}

install_dirs() {
  install -d -m 0755 -o root -g root /usr/local/bin "${SHARE_DIR}"
  # Existing service directories keep their mode; apply_service_ownership sets the owner.
  ensure_service_dir 0755 "${CONFIG_DIR}"
  ensure_service_dir 0750 "${DATA_DIR}" "${LOG_DIR}"
  install -d -m 0750 -o root -g root "${BACKUP_DIR}"
}

apply_service_ownership() {
  # Release backups stay with root; everything else belongs to the service account.
  python3 "${SAFETY}" own "${TRANSACTION}" "${SERVICE_UID}" "${SERVICE_GID}" "${BACKUP_DIR}" "${CONFIG_DIR}" "${DATA_DIR}" "${LOG_DIR}" \
    || die "cannot hand the service directories to ${SERVICE_USER}"
}


install_payload() {
  if [[ -n "${BINARY_PATH}" ]]; then
    [[ -f "${BINARY_PATH}" ]] || die "binary not found: ${BINARY_PATH}"
    replace_file "${BINARY_PATH}" "${INSTALL_BIN}" 0755
    return
  fi
  [[ -f "${ARCHIVE_PATH}" ]] || die "archive not found: ${ARCHIVE_PATH}"
  local root
  PAYLOAD_TMP="$(mktemp -d)"
  python3 "${SAFETY}" extract "${ARCHIVE_PATH}" "${PAYLOAD_TMP}"
  root="${PAYLOAD_TMP}/agenthub-webd-linux-x86_64"
  [[ -x "${root}/bin/${BIN_NAME}" ]] || die "archive missing bin/${BIN_NAME}"
  replace_file "${root}/bin/${BIN_NAME}" "${INSTALL_BIN}" 0755
  if [[ -d "${root}/deploy" ]]; then
    [[ ! -f "${root}/deploy/update.sh" ]] || replace_file "${root}/deploy/update.sh" "${UPDATE_BIN}" 0755
  fi
}


install_config() {
  local source_dir
  source_dir="$(script_dir)"

  if [[ ! -f "${CONFIG_FILE}" || "${FORCE_CONFIG}" -eq 1 ]]; then
    replace_file "${source_dir}/config.example.toml" "${CONFIG_FILE}" 0640

  fi
  if [[ ! -f "${ENV_FILE}" ]]; then
    replace_file "${source_dir}/env.example" "${ENV_FILE}" 0600
  fi
  snapshot_file "${ENV_FILE}"
  snapshot_file "${CONFIG_FILE}"
  ensure_secret_key
}

ensure_secret_key() {
  python3 - "${ENV_FILE}" <<'PYKEY'
from pathlib import Path
import os
import secrets
import sys
import tempfile

path = Path(sys.argv[1])
text = path.read_text()
key = "AGENTHUB_SECRET_KEY"

def entry(line):
    name, _, value = line.strip().removeprefix("export ").partition("=")
    return name.strip(), value.strip().strip('"').strip("'")

def read_key(source, name):
    if source.is_file():
        return next((value for line in source.read_text().splitlines()
                     for field, value in [entry(line)] if field == name and value), "")
    return ""

secret = read_key(path, key)
if not secret:
    secret = secrets.token_urlsafe(32)
    lines = text.splitlines(keepends=True)
    replaced = False
    updated = []
    for line in lines:
        if entry(line)[0] == key:
            if not replaced:
                updated.append(f"{key}={secret}\n")
                replaced = True
        else:
            updated.append(line)
    if not replaced:
        if updated and not updated[-1].endswith("\n"):
            updated.append("\n")
        updated.append(f"{key}={secret}\n")
    fd, pending = tempfile.mkstemp(dir=path.parent, prefix=".env-")
    try:
        with os.fdopen(fd, "w") as output:
            output.write("".join(updated))
            output.flush()
            os.fsync(output.fileno())
        os.replace(pending, path)
    finally:
        Path(pending).unlink(missing_ok=True)
path.chmod(0o600)
PYKEY
}


# install_provider_session_write_paths ENV_FILE CONFIG_FILE DROPIN_DIR
install_provider_session_write_paths() {
  local env_file="$1" config_file="$2" dropin_dir="$3"
  local source_dir rendered dropin="${dropin_dir}/${PROVIDER_PATHS_DROPIN_NAME}"
  source_dir="$(script_dir)"
  rendered="$(mktemp)"
  if ! python3 "${source_dir}/provider-session-write-paths.py" "${env_file}" "${config_file}" "${rendered}"; then
    rm -- "${rendered}"
    die "invalid custom provider session root in ${env_file}"
  fi
  if [[ -e "${dropin}" || -L "${dropin}" ]]; then
    if [[ ! -f "${dropin}" || -L "${dropin}" ]]; then
      rm -- "${rendered}"
      die "managed provider path drop-in is not a regular file: ${dropin}"
    fi
  fi
  if [[ -s "${rendered}" ]]; then
    install -d -m 0755 -o root -g root "${dropin_dir}"
    replace_file "${rendered}" "${dropin}" 0644
  elif [[ -f "${dropin}" ]]; then
    snapshot_file "${dropin}"
    rm -- "${dropin}"
  fi
  rm -- "${rendered}"
}

# Each instance reads only its own /etc/agenthub-webd-ACCOUNT settings.
install_instance_provider_session_write_paths() {
  local instance config_dir
  [[ "${#ACTIVE_INSTANCES[@]}" -gt 0 ]] || return 0
  for instance in "${ACTIVE_INSTANCES[@]}"; do
    config_dir="${CONFIG_DIR}-${instance}"
    install_provider_session_write_paths "${config_dir}/env" "${config_dir}/config.toml" "${SYSTEMD_DIR}/${SERVICE_NAME}@${instance}.service.d"
  done
}

install_systemd() {
  local source_dir rendered
  source_dir="$(script_dir)"
  rendered="${TRANSACTION}/main-unit"
  python3 "${SAFETY}" render-unit "${source_dir}/systemd.service" "${rendered}" "${SERVICE_USER}" "${SERVICE_GROUP}" "${SERVICE_HOME}" \
    || die "cannot render the service unit for account ${SERVICE_USER}"
  replace_file "${rendered}" "${SYSTEMD_UNIT}" 0644
  replace_file "${source_dir}/systemd@.service" "${SYSTEMD_TEMPLATE_UNIT}" 0644
  install_provider_session_write_paths "${ENV_FILE}" "${CONFIG_FILE}" "${SYSTEMD_DROPIN_DIR}"
  install_instance_provider_session_write_paths
  systemctl daemon-reload
  if [[ "${ENABLE_SERVICE}" -eq 1 ]]; then
    systemctl enable "${SERVICE_NAME}.service"
    systemctl restart "${SERVICE_NAME}.service"
  fi
}

wait_healthy() {
  local attempt
  for ((attempt = 0; attempt < HEALTH_ATTEMPTS; attempt++)); do
    if "$@" >/dev/null 2>&1; then return 0; fi
    sleep 0.2
  done
  return 1
}

# Each instance answers on its own socket, reachable only by its account.
restart_instances() {
  local instance
  [[ "${#ACTIVE_INSTANCES[@]}" -gt 0 ]] || return 0
  for instance in "${ACTIVE_INSTANCES[@]}"; do
    systemctl restart "${SERVICE_NAME}@${instance}.service"
    wait_healthy runuser -u "${instance}" -- "${INSTALL_BIN}" health \
      || die "SSH service health check failed for instance ${instance}"
  done
}

# After a rollback no instance may keep running the release that was just removed.
restart_rolled_back_instances() {
  local instance
  [[ "${ENABLE_SERVICE}" -eq 1 && "${#ACTIVE_INSTANCES[@]}" -gt 0 ]] || return 0
  for instance in "${ACTIVE_INSTANCES[@]}"; do
    systemctl restart "${SERVICE_NAME}@${instance}.service" || true
  done
}

SAFETY="$(script_dir)/install-safety.py"
TRANSACTION=""
PAYLOAD_TMP=""
INSTALL_SUCCEEDED=0
WAS_ACTIVE=0

snapshot_file() { python3 "${SAFETY}" snapshot "${TRANSACTION}" "$1"; }
replace_file() { python3 "${SAFETY}" replace "${TRANSACTION}" "$1" "$2" "$3"; }
finish_install() {
  local status=$?
  trap - EXIT
  if [[ "${INSTALL_SUCCEEDED}" -eq 0 && -n "${TRANSACTION}" ]]; then
    if python3 "${SAFETY}" rollback "${TRANSACTION}"; then
      systemctl daemon-reload || true
      if [[ "${WAS_ACTIVE}" -eq 1 ]]; then systemctl restart "${SERVICE_NAME}.service" || true; fi
      restart_rolled_back_instances
    else
      log "rollback incomplete; installation backup retained"
      return 1
    fi
  fi
  [[ -z "${PAYLOAD_TMP}" ]] || rm -r -- "${PAYLOAD_TMP}"
  [[ -z "${TRANSACTION}" ]] || rm -r -- "${TRANSACTION}"
  return "${status}"
}

main() {
  parse_args "$@"
  if [[ "${CHECK_ONLY}" -eq 1 ]]; then
    check_layout
    return
  fi
  require_root
  require_command python3
  if [[ -z "${BINARY_PATH}" ]]; then require_command minisign; fi
  TRANSACTION="$(mktemp -d)"
  trap finish_install EXIT
  if systemctl is-active --quiet "${SERVICE_NAME}.service"; then WAS_ACTIVE=1; fi
  resolve_service_account
  record_active_instances
  install_dirs
  install_payload

  replace_file "${SAFETY}" "${SHARE_DIR}/install-safety.py" 0644
  replace_file "$(script_dir)/updater.pub" "${SHARE_DIR}/updater.pub" 0644
  install_config
  apply_service_ownership
  install_systemd
  if [[ "${ENABLE_SERVICE}" -eq 1 ]]; then
    systemctl is-active --quiet "${SERVICE_NAME}.service"
    wait_healthy "${INSTALL_BIN}" health || die "SSH service health check failed"
    restart_instances
  fi
  INSTALL_SUCCEEDED=1
  log "installed ${INSTALL_BIN}"
}

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then main "$@"; fi
