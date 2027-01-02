#!/usr/bin/python3 -I
"""PAM auth helper that asks a Waddle server to approve SSH-originated `sudo` commands.

Install on a Linux host (root-owned, mode 0755):
  /usr/local/libexec/waddle-sudo-pam.py
Config file (root-owned, dir 0700, file 0600):
  /etc/waddle-sudo/config.json:
    {"url": "http://<waddle-host>:7420", "token": "<from waddle sudo token <host>>", "timeout": 60}
PAM line at top of /etc/pam.d/sudo (ahead of system-auth / common-auth):
  auth sufficient pam_exec.so seteuid quiet quiet_log type=auth /usr/local/libexec/waddle-sudo-pam.py

Exits 0 only on explicit approval; exits 1 on local (non-SSH) sessions, denial, timeout,
signals, or any error so PAM falls through to normal password authentication.
"""

import json
import os
import shlex
import signal
import sys
import syslog
import urllib.error
import urllib.request

CONFIG_PATH = "/etc/waddle-sudo/config.json"
SSH_ANCESTORS = {"sshd", "sshd-session", "tailscaled"}
DEFAULT_TIMEOUT = 60


def log(priority: int, msg: str) -> None:
    syslog.syslog(priority | syslog.LOG_AUTHPRIV, msg)


def proc_comm_and_ppid(pid: int) -> tuple[str, int] | None:
    try:
        with open(f"/proc/{pid}/comm", "r", encoding="utf-8", errors="replace") as f:
            comm = f.read().strip()
        with open(f"/proc/{pid}/stat", "r", encoding="utf-8", errors="replace") as f:
            stat = f.read()
        # Process name inside `(...)` may contain spaces or parens; parse after last `)`.
        rparen = stat.rfind(")")
        if rparen < 0:
            return None
        fields = stat[rparen + 2 :].split()
        ppid = int(fields[1])
        return comm, ppid
    except (OSError, ValueError, IndexError):
        return None


def has_ssh_ancestor(start_pid: int) -> bool:
    pid = start_pid
    seen: set[int] = set()
    while pid > 1 and pid not in seen:
        seen.add(pid)
        info = proc_comm_and_ppid(pid)
        if info is None:
            return False
        comm, ppid = info
        if comm in SSH_ANCESTORS:
            return True
        pid = ppid
    return False


def read_parent_cmdline(ppid: int) -> str:
    try:
        with open(f"/proc/{ppid}/cmdline", "rb") as f:
            raw = f.read()
        parts = [p.decode("utf-8", errors="replace") for p in raw.split(b"\x00") if p]
        if parts:
            return shlex.join(parts)
    except OSError:
        pass
    return "sudo"


def main() -> int:
    if os.environ.get("PAM_TYPE") != "auth":
        return 1

    ppid = os.getppid()
    if not has_ssh_ancestor(ppid):
        # Local console/desktop sudo: skip quietly and fall through to password auth.
        return 1

    syslog.openlog("waddle-sudo-pam", syslog.LOG_PID, syslog.LOG_AUTHPRIV)

    def handle_signal(signum: int, _frame: object) -> None:
        log(syslog.LOG_NOTICE, f"cancelled by signal {signum}")
        sys.exit(1)

    for sig in (signal.SIGTERM, signal.SIGHUP, signal.SIGINT):
        signal.signal(sig, handle_signal)

    try:
        with open(CONFIG_PATH, "r", encoding="utf-8") as f:
            cfg = json.load(f)
        base_url = str(cfg["url"]).rstrip("/")
        token = str(cfg["token"]).strip()
        timeout = int(cfg.get("timeout", DEFAULT_TIMEOUT))
        if not base_url or not token:
            raise ValueError("missing url or token")
        timeout = max(5, min(timeout, 120))
    except Exception as exc:
        log(syslog.LOG_ERR, f"config error ({CONFIG_PATH}): {exc}")
        return 1

    user = os.environ.get("PAM_USER") or os.environ.get("USER") or "unknown"
    rhost = (os.environ.get("PAM_RHOST") or "").strip() or None
    command = read_parent_cmdline(ppid)

    payload: dict[str, object] = {
        "user": user,
        "command": command,
        "timeout_s": timeout,
    }
    if rhost:
        payload["rhost"] = rhost

    log(syslog.LOG_INFO, f"requesting approval for user={user} rhost={rhost or '-'} cmd={command}")

    req = urllib.request.Request(
        f"{base_url}/api/sudo/request",
        data=json.dumps(payload).encode("utf-8"),
        headers={
            "Authorization": f"Bearer {token}",
            "Content-Type": "application/json",
        },
        method="POST",
    )

    try:
        with urllib.request.urlopen(req, timeout=timeout + 5) as resp:
            if resp.status != 200:
                log(syslog.LOG_WARNING, f"unexpected HTTP {resp.status} for user={user}")
                return 1
            body = json.loads(resp.read().decode("utf-8", errors="replace"))
    except urllib.error.HTTPError as exc:
        log(syslog.LOG_NOTICE, f"not approved (HTTP {exc.code}) for user={user} cmd={command}")
        return 1
    except Exception as exc:
        log(syslog.LOG_ERR, f"request failed for user={user}: {exc}")
        return 1

    decision = body.get("decision")
    if decision == "allow":
        log(syslog.LOG_NOTICE, f"approved for user={user} cmd={command}")
        return 0
    log(syslog.LOG_NOTICE, f"denied ({decision}) for user={user} cmd={command}")
    return 1


if __name__ == "__main__":
    sys.exit(main())
