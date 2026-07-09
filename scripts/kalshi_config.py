"""Load Kalshi credentials from repo-root .env (never commit real values)."""

from __future__ import annotations

import os
from pathlib import Path


def repo_root() -> Path:
    return Path(__file__).resolve().parent.parent


def load_dotenv() -> None:
    env_path = repo_root() / ".env"
    if not env_path.is_file():
        return
    for line in env_path.read_text().splitlines():
        line = line.strip()
        if not line or line.startswith("#") or "=" not in line:
            continue
        key, _, value = line.partition("=")
        os.environ.setdefault(key.strip(), value.strip())


def kalshi_credentials() -> tuple[str, str]:
    load_dotenv()
    key_id = os.environ.get("KALSHI_API_KEY_ID", "").strip()
    key_path = os.environ.get("KALSHI_PRIVATE_KEY_PATH", "").strip()
    if not key_id or not key_path:
        raise SystemExit(
            "Missing KALSHI_API_KEY_ID or KALSHI_PRIVATE_KEY_PATH in .env (see .env.example)"
        )
    return key_id, key_path
