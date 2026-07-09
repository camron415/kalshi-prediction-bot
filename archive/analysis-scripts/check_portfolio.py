#!/usr/bin/env python3
"""Check actual Kalshi portfolio and recent orders."""
import base64, json, time, requests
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
        pk.sign(
            msg.encode(),
            padding.PSS(mgf=padding.MGF1(hashes.SHA256()), salt_length=padding.PSS.DIGEST_LENGTH),
            hashes.SHA256(),
        )
    ).decode()
    headers = {
        "KALSHI-ACCESS-KEY": KEY_ID,
        "KALSHI-ACCESS-SIGNATURE": sig,
        "KALSHI-ACCESS-TIMESTAMP": ts,
    }
    r = requests.get(f"{API_BASE}{path}", headers=headers, timeout=10)
    if not r.ok:
        print(f"ERR {r.status_code}: {r.text}")
        return None
    return r.json()

# 1) Portfolio positions
print("=== PORTFOLIO POSITIONS (unsettled) ===")
data = api_get("/portfolio/positions?settlement_status=unsettled&limit=100")
if data:
    for p in data.get("market_positions", []):
        t = p.get("ticker", "?")
        print(f"  {t}: yes={p.get('yes_sub_total',0)} no={p.get('no_sub_total',0)} "
              f"realized_pnl={p.get('realized_pnl','?')} fees={p.get('fees_paid','?')}")

print("\n=== PORTFOLIO POSITIONS (settled) ===")
data2 = api_get("/portfolio/positions?settlement_status=settled&limit=100")
if data2:
    for p in data2.get("market_positions", []):
        t = p.get("ticker", "?")
        print(f"  {t}: yes={p.get('yes_sub_total',0)} no={p.get('no_sub_total',0)} "
              f"realized_pnl={p.get('realized_pnl','?')} fees={p.get('fees_paid','?')}")

# 2) Recent executed orders
print("\n=== RECENT EXECUTED ORDERS (last 20) ===")
orders = api_get("/portfolio/orders?limit=20&status=executed")
if orders:
    for o in orders.get("orders", []):
        t = o.get("ticker", "?")
        action = o.get("action", "?")
        side = o.get("side", "?")
        yes_p = o.get("yes_price", "?")
        no_p = o.get("no_price", "?")
        taker = o.get("taker_fill_count") or 0
        maker = o.get("maker_fill_count") or 0
        total = o.get("total_count", "?")
        created = o.get("created_time", "?")
        print(f"  {action} {side} {t} yes={yes_p} no={no_p} "
              f"filled={taker}+{maker}/{total} @ {created}")

# 3) Check for any resting orders
print("\n=== RESTING ORDERS ===")
resting = api_get("/portfolio/orders?limit=20&status=resting")
if resting:
    for o in resting.get("orders", []):
        t = o.get("ticker", "?")
        action = o.get("action", "?")
        side = o.get("side", "?")
        print(f"  {action} {side} {t} yes={o.get('yes_price')} no={o.get('no_price')}")
    if not resting.get("orders"):
        print("  (none)")
