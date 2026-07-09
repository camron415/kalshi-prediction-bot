#!/usr/bin/env python3
"""Check Kalshi portfolio with correct field names."""
import base64, json, os, time, requests
from cryptography.hazmat.primitives import serialization, hashes
from cryptography.hazmat.primitives.asymmetric import padding

import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
from scripts.kalshi_config import kalshi_credentials

API_BASE = "https://api.elections.kalshi.com/trade-api/v2"
KEY_ID, KEY_PATH = kalshi_credentials()

with open(KEY_PATH, "rb") as f:
    pk = serialization.load_pem_private_key(f.read(), password=None)

def api_get(path):
    ts = str(int(time.time() * 1000))
    sign_path = path.split("?")[0]
    msg = f"{ts}GET/trade-api/v2{sign_path}"
    sig = base64.b64encode(
        pk.sign(msg.encode(), padding.PSS(mgf=padding.MGF1(hashes.SHA256()), salt_length=padding.PSS.DIGEST_LENGTH), hashes.SHA256())
    ).decode()
    headers = {"KALSHI-ACCESS-KEY": KEY_ID, "KALSHI-ACCESS-SIGNATURE": sig, "KALSHI-ACCESS-TIMESTAMP": ts}
    r = requests.get(f"{API_BASE}{path}", headers=headers, timeout=10)
    return r.json() if r.ok else None

print("=== BALANCE ===")
bal = api_get("/portfolio/balance")
if bal:
    balance = bal.get("balance", 0)
    pv = bal.get("portfolio_value", 0)
    print(f"  Cash: ${balance/100:.2f}")
    print(f"  Portfolio: ${pv/100:.2f}")
    print(f"  Total: ${(balance+pv)/100:.2f}")

# Cursor-based pagination to get ALL unsettled positions
all_positions = []
cursor = None
while True:
    path = "/portfolio/positions?settlement_status=unsettled&limit=200"
    if cursor:
        path += f"&cursor={cursor}"
    data = api_get(path)
    if not data:
        break
    batch = data.get("market_positions", [])
    all_positions.extend(batch)
    cursor = data.get("cursor")
    if not cursor or not batch:
        break

print(f"\n=== UNSETTLED POSITIONS ({len(all_positions)} total) ===")
active = []
for p in all_positions:
    t = p.get("ticker", "?")
    pos_fp = float(p.get("position_fp", "0"))
    exposure = float(p.get("market_exposure_dollars", "0"))
    rpnl = float(p.get("realized_pnl_dollars", "0"))
    fees = float(p.get("fees_paid_dollars", "0"))
    if pos_fp != 0 or exposure != 0:
        side = "YES" if pos_fp > 0 else "NO" if pos_fp < 0 else "?"
        qty = abs(pos_fp)
        active.append({"ticker": t, "side": side, "qty": qty, "exposure": exposure, "rpnl": rpnl})
        print(f"  {t}: {side} x{qty:.0f} exposure=${exposure:.2f} rpnl=${rpnl:.2f}")

print(f"\nActive positions: {len(active)}")
total_exposure = sum(p["exposure"] for p in active)
print(f"Total exposure: ${total_exposure:.2f}")

# Compare with our local restored positions
print("\n=== COMPARING WITH LOCAL ===")
import subprocess

vps_ssh = os.environ.get("VPS_SSH_TARGET", "").strip()
if not vps_ssh:
    raise SystemExit("Set VPS_SSH_TARGET in .env (e.g. user@your-vps-host)")

result = subprocess.run(
    ["ssh", vps_ssh, "cat /root/kalshi-bot/data/positions.json"],
    capture_output=True,
    text=True,
)
local = json.loads(result.stdout)
local_pos = local.get("positions", {})
local_open = set(k for k, v in local_pos.items() if v.get("status") == "open")

kalshi_tickers = set(p["ticker"] for p in active)

missing_from_local = kalshi_tickers - local_open
extra_in_local = local_open - kalshi_tickers

if missing_from_local:
    print(f"\nMISSING from local ({len(missing_from_local)}):")
    for t in sorted(missing_from_local):
        pos = next(p for p in active if p["ticker"] == t)
        print(f"  {t}: {pos['side']} x{pos['qty']:.0f} exposure=${pos['exposure']:.2f}")

if extra_in_local:
    print(f"\nEXTRA in local ({len(extra_in_local)}) - settled or not on Kalshi:")
    for t in sorted(extra_in_local):
        print(f"  {t}")

if not missing_from_local and not extra_in_local:
    print("  PERFECT MATCH!")
