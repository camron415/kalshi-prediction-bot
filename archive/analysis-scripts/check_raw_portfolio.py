#!/usr/bin/env python3
"""Check raw Kalshi position data fields."""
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

# Get raw position data
data = api_get("/portfolio/positions?settlement_status=unsettled&limit=5")
if data:
    positions = data.get("market_positions", [])
    if positions:
        print("=== RAW FIRST POSITION ===")
        print(json.dumps(positions[0], indent=2))
        print("\n=== ALL FIELDS ===")
        print(sorted(positions[0].keys()))
        
        # Check for any position with non-zero in any numeric field
        print("\n=== SCANNING FOR NON-ZERO FIELDS ===")
        for p in positions:
            for k, v in p.items():
                if isinstance(v, (int, float)) and v != 0 and k not in ("total_traded",):
                    print(f"  {p.get('ticker','?')}: {k}={v}")
                    break

# Also try the fills endpoint
print("\n=== RECENT FILLS ===")
fills = api_get("/portfolio/fills?limit=20")
if fills:
    for f in fills.get("fills", []):
        print(f"  {f.get('ticker','?')} {f.get('action','?')} {f.get('side','?')} count={f.get('count',0)} price={f.get('yes_price',0)} @ {f.get('created_time','?')[:19]}")
