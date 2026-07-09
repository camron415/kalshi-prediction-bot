#!/usr/bin/env python3
"""Check for any commodity/forex positions or orders on Kalshi."""
import base64, json, time, requests
from cryptography.hazmat.primitives import serialization, hashes
from cryptography.hazmat.primitives.asymmetric import padding

import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
from scripts.kalshi_config import kalshi_credentials

API_BASE = "https://api.elections.kalshi.com/trade-api/v2"
KEY_ID, KEY_PATH = kalshi_credentials()

TICKERS = ["KXGOLD", "KXBRENT", "KXSILVER", "KXCOPPER", "KXWTI", "KXNATGAS", "KXEURUSD", "KXUSDJPY"]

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

def is_commodity(ticker):
    return any(t in ticker for t in TICKERS)

# 1) Check unsettled portfolio positions
print("=== UNSETTLED POSITIONS ===")
data = api_get("/portfolio/positions?settlement_status=unsettled&limit=200")
if data:
    positions = data.get("market_positions", [])
    commod = [p for p in positions if is_commodity(p.get("ticker", ""))]
    if commod:
        for p in commod:
            t = p.get("ticker", "?")
            print(f"  *** {t}: yes={p.get('yes_sub_total',0)} no={p.get('no_sub_total',0)} pnl={p.get('realized_pnl','?')}")
    else:
        print("  No commodity/forex positions - all clear!")

# 2) Check resting orders
print("\n=== RESTING ORDERS ===")
resting = api_get("/portfolio/orders?limit=100&status=resting")
if resting:
    orders = resting.get("orders", [])
    commod = [o for o in orders if is_commodity(o.get("ticker", ""))]
    if commod:
        for o in commod:
            print(f"  *** RESTING: {o.get('action')} {o.get('side')} {o.get('ticker')} id={o.get('order_id')}")
    else:
        print(f"  No commodity/forex resting orders ({len(orders)} total resting)")

# 3) Check recent executed orders
print("\n=== RECENT EXECUTED ORDERS (commodity/forex only) ===")
executed = api_get("/portfolio/orders?limit=50&status=executed")
if executed:
    commod = [o for o in executed.get("orders", []) if is_commodity(o.get("ticker", ""))]
    if commod:
        for o in commod:
            print(f"  EXECUTED: {o.get('action')} {o.get('side')} {o.get('ticker')} filled={o.get('taker_fill_count',0)}+{o.get('maker_fill_count',0)}/{o.get('total_count')} @ {o.get('created_time','?')}")
    else:
        print("  None - orders were never filled.")

# 4) Check cancelled orders
print("\n=== RECENTLY CANCELLED ORDERS (commodity/forex only) ===")
cancelled = api_get("/portfolio/orders?limit=50&status=canceled")
if cancelled:
    commod = [o for o in cancelled.get("orders", []) if is_commodity(o.get("ticker", ""))]
    if commod:
        for o in commod:
            print(f"  CANCELLED: {o.get('action')} {o.get('side')} {o.get('ticker')} @ {o.get('created_time','?')}")
    else:
        print("  None found in recent cancelled orders.")
