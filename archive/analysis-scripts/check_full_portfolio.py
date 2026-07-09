#!/usr/bin/env python3
"""Check Kalshi portfolio and balance - full detail."""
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
        pk.sign(msg.encode(), padding.PSS(mgf=padding.MGF1(hashes.SHA256()), salt_length=padding.PSS.DIGEST_LENGTH), hashes.SHA256())
    ).decode()
    headers = {"KALSHI-ACCESS-KEY": KEY_ID, "KALSHI-ACCESS-SIGNATURE": sig, "KALSHI-ACCESS-TIMESTAMP": ts}
    r = requests.get(f"{API_BASE}{path}", headers=headers, timeout=10)
    return r.json() if r.ok else None

# 1) Balance
print("=== BALANCE ===")
bal = api_get("/portfolio/balance")
if bal:
    print(json.dumps(bal, indent=2))

# 2) ALL positions (unsettled)
print("\n=== UNSETTLED POSITIONS ===")
data = api_get("/portfolio/positions?settlement_status=unsettled&limit=200")
if data:
    all_pos = data.get("market_positions", [])
    print(f"Total: {len(all_pos)}")
    has_holdings = 0
    for p in all_pos:
        t = p.get("ticker", "?")
        yes_q = p.get("yes_sub_total", 0)
        no_q = p.get("no_sub_total", 0)
        if yes_q != 0 or no_q != 0:
            has_holdings += 1
            rpnl = p.get("realized_pnl", "?")
            fees = p.get("fees_paid", "?")
            print(f"  {t}: yes={yes_q} no={no_q} pnl={rpnl} fees={fees}")
    print(f"With holdings: {has_holdings}")
    if has_holdings == 0 and all_pos:
        print("First 3 (zero qty):")
        for p in all_pos[:3]:
            print(f"  {p.get('ticker','?')}: yes={p.get('yes_sub_total',0)} no={p.get('no_sub_total',0)}")

# 3) Settled positions (recent)
print("\n=== RECENTLY SETTLED ===")
data2 = api_get("/portfolio/positions?settlement_status=settled&limit=50")
if data2:
    settled = data2.get("market_positions", [])
    print(f"Total settled (last 50): {len(settled)}")
    total_pnl = 0
    for p in settled:
        t = p.get("ticker", "?")
        rpnl = p.get("realized_pnl", 0) or 0
        total_pnl += rpnl
    print(f"Total settled PnL: {total_pnl}")
    # Show last 10
    for p in settled[:10]:
        t = p.get("ticker", "?")
        yes_q = p.get("yes_sub_total", 0)
        no_q = p.get("no_sub_total", 0)
        rpnl = p.get("realized_pnl", 0)
        print(f"  {t}: yes={yes_q} no={no_q} pnl={rpnl}")

# 4) Recent executed orders
print("\n=== RECENT ORDERS (last 30) ===")
orders = api_get("/portfolio/orders?limit=30")
if orders:
    for o in orders.get("orders", []):
        t = o.get("ticker", "?")
        status = o.get("status", "?")
        action = o.get("action", "?")
        side = o.get("side", "?")
        created = o.get("created_time", "?")[:19]
        fill_t = o.get("taker_fill_count", 0) or 0
        fill_m = o.get("maker_fill_count", 0) or 0
        total = o.get("total_count", "?")
        print(f"  [{status}] {action} {side} {t} filled={fill_t}+{fill_m}/{total} @ {created}")
