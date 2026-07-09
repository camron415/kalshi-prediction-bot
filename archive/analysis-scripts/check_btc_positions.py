#!/usr/bin/env python3
"""Check the two BTC bucket positions: what Kalshi has vs what bot tracks."""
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

# 1. All unsettled positions  
print("=== ALL UNSETTLED POSITIONS ===")
data = api_get("/portfolio/positions?settlement_status=unsettled&limit=200")
if data:
    positions = data.get("market_positions", [])
    print(f"Total unsettled: {len(positions)}")
    print()
    
    btc_bucket = [p for p in positions if "KXBTC-" in p.get("ticker","") and "-B" in p.get("ticker","")]
    print(f"BTC bucket positions: {len(btc_bucket)}")
    for p in btc_bucket:
        print(f"\n--- {p.get('ticker')} ---")
        print(json.dumps(p, indent=2))

# 2. Recent fills for BTC bucket  
print("\n=== RECENT BTC BUCKET FILLS ===")
fills = api_get("/portfolio/fills?limit=100")
if fills:
    for f in fills.get("fills", []):
        t = f.get("ticker", "")
        if "KXBTC-" in t and "-B6" in t:  # bucket markets with 6xxxx range
            print(f"  {t} | {f.get('action')} {f.get('side')} {f.get('count')}x | yes_price={f.get('yes_price')} no_price={f.get('no_price')} | {f.get('created_time','')[:19]}")

# 3. Recent orders for BTC bucket
print("\n=== RECENT BTC BUCKET ORDERS ===")
for status in ["resting", "executed", "pending"]:
    orders = api_get(f"/portfolio/orders?limit=50&status={status}")
    if orders:
        for o in orders.get("orders", []):
            t = o.get("ticker", "")
            if "KXBTC-" in t and "-B6" in t:
                print(f"  [{status}] {t} | {o.get('action')} {o.get('side')} {o.get('remaining_count')}/{o.get('count')}x @{o.get('yes_price',o.get('no_price','?'))}¢ | {o.get('created_time','')[:19]}")
