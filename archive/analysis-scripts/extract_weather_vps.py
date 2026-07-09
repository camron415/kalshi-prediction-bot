#!/usr/bin/env python3
"""Run on VPS: Extract all weather shadow trades from all data sources."""
import json
import os
import glob
import sys

PREFIXES = ("KXHIGH", "KXLOWT", "KXSNOW")

def is_weather(ticker):
    return any(ticker.startswith(p) for p in PREFIXES)

def make_key(pos):
    ticker = pos.get("ticker", "")
    side = pos.get("side", "")
    opened = (pos.get("opened_at") or pos.get("entry_time") or "")[:19]
    return f"{ticker}|{side}|{opened}"

all_positions = {}

# 1. Current shadow_positions.json
print("=== Current shadow_positions.json ===", file=sys.stderr)
try:
    with open("/root/kalshi-bot/data/shadow_positions.json", errors='replace') as f:
        raw = f.read()
    # Try to fix control characters
    import re
    raw = re.sub(r'[\x00-\x08\x0b\x0c\x0e-\x1f]', '', raw)
    data = json.loads(raw)
    positions = data if isinstance(data, list) else data.get("positions", [])
    weather = [p for p in positions if is_weather(p.get("ticker", ""))]
    resolved = [p for p in weather if p.get("status") == "resolved"]
    print(f"  {len(weather)} weather ({len(resolved)} resolved)", file=sys.stderr)
    for p in weather:
        key = make_key(p)
        all_positions[key] = p
except Exception as e:
    print(f"  Error: {e}", file=sys.stderr)

# 2. shadow_trades.jsonl
print("=== shadow_trades.jsonl ===", file=sys.stderr)
try:
    count = 0
    with open("/root/kalshi-bot/data/shadow_trades.jsonl") as f:
        for line in f:
            try:
                d = json.loads(line.strip())
                if is_weather(d.get("ticker", "")):
                    key = make_key(d)
                    if key not in all_positions:
                        all_positions[key] = d
                        count += 1
                    else:
                        # Merge missing fields
                        existing = all_positions[key]
                        for k, v in d.items():
                            if k not in existing or existing[k] is None:
                                existing[k] = v
            except:
                pass
    print(f"  {count} new weather entries from JSONL", file=sys.stderr)
except Exception as e:
    print(f"  Error: {e}", file=sys.stderr)

# 3. All backup JSON files
print("=== Backup files ===", file=sys.stderr)
backup_patterns = [
    "/root/kalshi-bot/data/shadow_positions*.json",
    "/root/kalshi-bot/data/backups/*.json",
    "/root/kalshi-bot/data/backups/**/*.json",
    "/root/kalshi-bot/data/*backup*.json",
    "/root/kalshi-bot/data/archive/*.json",
]
seen_files = set()
for pat in backup_patterns:
    for filepath in glob.glob(pat, recursive=True):
        if filepath in seen_files:
            continue
        seen_files.add(filepath)
        if filepath == "/root/kalshi-bot/data/shadow_positions.json":
            continue
        try:
            with open(filepath, errors='replace') as f:
                raw = f.read()
            raw = re.sub(r'[\x00-\x08\x0b\x0c\x0e-\x1f]', '', raw)
            data = json.loads(raw)
            positions = data if isinstance(data, list) else data.get("positions", [])
            new_count = 0
            for p in positions:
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
                print(f"  {os.path.basename(filepath)}: +{new_count} new", file=sys.stderr)
        except Exception as e:
            pass

# 4. Check for weather-specific archive files
print("=== Weather-specific files ===", file=sys.stderr)
for pat in ["/root/kalshi-bot/data/weather*.json", "/root/kalshi-bot/data/*weather*.json"]:
    for filepath in glob.glob(pat):
        if filepath in seen_files:
            continue
        seen_files.add(filepath)
        try:
            with open(filepath) as f:
                data = json.load(f)
            positions = data if isinstance(data, list) else data.get("positions", [])
            new_count = 0
            for p in positions:
                if is_weather(p.get("ticker", "")):
                    key = make_key(p)
                    if key not in all_positions:
                        all_positions[key] = p
                        new_count += 1
            if new_count > 0:
                print(f"  {os.path.basename(filepath)}: +{new_count}", file=sys.stderr)
        except:
            pass

# Summary to stderr
positions_list = list(all_positions.values())
resolved = [p for p in positions_list if p.get("status") == "resolved"]
dates = sorted(set((p.get("opened_at") or p.get("entry_time") or "")[:10] for p in positions_list if (p.get("opened_at") or p.get("entry_time") or "")))
print(f"\n{'='*60}", file=sys.stderr)
print(f"TOTAL: {len(positions_list)} unique weather trades ({len(resolved)} resolved)", file=sys.stderr)
print(f"Dates: {dates}", file=sys.stderr)

# Output JSON to stdout
print(json.dumps(positions_list))
