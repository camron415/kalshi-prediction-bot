#!/usr/bin/env python3
"""Run on VPS: Extract weather shadow trades from JSON position files only (skip JSONL)."""
import json, os, glob, re, sys

PREFIXES = ("KXHIGH", "KXLOWT", "KXSNOW")

def is_weather(ticker):
    return any(ticker.startswith(p) for p in PREFIXES)

def make_key(pos):
    ticker = pos.get("ticker", "")
    side = pos.get("side", "")
    opened = (pos.get("opened_at") or pos.get("entry_time") or "")[:19]
    return f"{ticker}|{side}|{opened}"

all_positions = {}

# Find ALL json files in data directory
json_files = glob.glob("/root/kalshi-bot/data/**/*.json", recursive=True)
json_files += glob.glob("/root/kalshi-bot/data/*.json")
json_files = sorted(set(json_files))

print(f"Found {len(json_files)} JSON files total", file=sys.stderr)

for filepath in json_files:
    try:
        size = os.path.getsize(filepath)
        if size > 200_000_000:  # skip files > 200MB
            print(f"  SKIP (too large {size/1e6:.0f}MB): {filepath}", file=sys.stderr)
            continue
        with open(filepath, errors='replace') as f:
            raw = f.read()
        raw = re.sub(r'[\x00-\x08\x0b\x0c\x0e-\x1f]', '', raw)
        data = json.loads(raw)
        positions = data if isinstance(data, list) else data.get("positions", [])
        if not isinstance(positions, list):
            continue
        new_count = 0
        for p in positions:
            if not isinstance(p, dict):
                continue
            if is_weather(p.get("ticker", "")):
                key = make_key(p)
                if key not in all_positions:
                    all_positions[key] = p
                    new_count += 1
                else:
                    existing = all_positions[key]
                    for k, v in p.items():
                        if k not in existing or existing[k] is None:
                            existing[k] = v
        if new_count > 0:
            print(f"  +{new_count} from {os.path.basename(filepath)}", file=sys.stderr)
    except Exception as e:
        pass

# Summary
positions_list = list(all_positions.values())
resolved = [p for p in positions_list if p.get("status") == "resolved"]
dates = sorted(set((p.get("opened_at") or p.get("entry_time") or "")[:10] for p in positions_list if (p.get("opened_at") or p.get("entry_time") or "")))

print(f"\nTOTAL: {len(positions_list)} unique weather trades ({len(resolved)} resolved)", file=sys.stderr)
print(f"Dates: {dates}", file=sys.stderr)

# Side/type breakdown
yes_c = sum(1 for p in positions_list if p.get("side") == "YES")
no_c = sum(1 for p in positions_list if p.get("side") == "NO")
high_c = sum(1 for p in positions_list if p.get("ticker","").startswith("KXHIGH"))
low_c = sum(1 for p in positions_list if p.get("ticker","").startswith("KXLOWT"))
print(f"YES: {yes_c}, NO: {no_c}, High: {high_c}, Low: {low_c}", file=sys.stderr)

json.dump(positions_list, sys.stdout)
