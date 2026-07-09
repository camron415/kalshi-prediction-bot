#!/usr/bin/env python3
"""Merge local weather data sources and produce final consolidated file."""
import json
import os
from collections import Counter

DATA_FILE = "data/weather_shadow_all.json"
OLD_FILE = "data/weather_all.json"

def make_key(p):
    t = p.get("ticker", "")
    s = p.get("side", "")
    o = (p.get("opened_at") or p.get("entry_time") or "")[:19]
    return f"{t}|{s}|{o}"

# Load current VPS data
with open(DATA_FILE) as f:
    current = json.load(f)

keys = set()
for p in current:
    keys.add(make_key(p))

print(f"Current: {len(current)} trades, {len(keys)} unique keys")

# Check old file
if os.path.exists(OLD_FILE):
    try:
        with open(OLD_FILE) as f:
            old = json.load(f)
        if isinstance(old, dict):
            old = old.get("positions", [])
        new = 0
        for p in old:
            key = make_key(p)
            if key not in keys:
                keys.add(key)
                current.append(p)
                new += 1
        print(f"From old weather_all.json: +{new} new")
    except Exception as e:
        print(f"Error with old file: {e}")

# Check any other local shadow files
for root, dirs, files in os.walk("data"):
    for fname in files:
        if not fname.endswith(".json"):
            continue
        if "shadow" not in fname.lower() and "weather" not in fname.lower():
            continue
        filepath = os.path.join(root, fname)
        if filepath in [DATA_FILE, OLD_FILE]:
            continue
        try:
            with open(filepath) as f:
                data = json.load(f)
            if isinstance(data, dict):
                positions = data.get("positions", data.get("open", []))
                if "resolved" in data:
                    positions = positions + data.get("resolved", [])
            elif isinstance(data, list):
                positions = data
            else:
                continue
            new = 0
            for p in positions:
                if not isinstance(p, dict):
                    continue
                ticker = p.get("ticker", "")
                if not any(ticker.startswith(pre) for pre in ("KXHIGH", "KXLOWT", "KXSNOW")):
                    continue
                key = make_key(p)
                if key not in keys:
                    keys.add(key)
                    current.append(p)
                    new += 1
            if new > 0:
                print(f"  +{new} from {filepath}")
        except:
            pass

# Date breakdown
dates = Counter()
for p in current:
    d = (p.get("opened_at") or p.get("entry_time") or "")[:10]
    dates[d] += 1

resolved = [p for p in current if p.get("status") == "resolved" or p.get("_source_status") == "resolved"]
open_t = [p for p in current if p.get("status") != "resolved" and p.get("_source_status") != "resolved"]

print(f"\nTotal unique: {len(current)}")
print(f"Resolved: {len(resolved)}, Open: {len(open_t)}")
print(f"\nDate breakdown:")
for d in sorted(dates):
    print(f"  {d}: {dates[d]} trades")

# Side / type breakdown
yes_c = sum(1 for p in current if p.get("side") == "YES")
no_c = sum(1 for p in current if p.get("side") == "NO")
high_c = sum(1 for p in current if p.get("ticker", "").startswith("KXHIGH"))
low_c = sum(1 for p in current if p.get("ticker", "").startswith("KXLOWT"))
print(f"\nYES: {yes_c}, NO: {no_c}")
print(f"High temp: {high_c}, Low temp: {low_c}")

# Print all unique field names
all_fields = set()
for p in current:
    all_fields.update(p.keys())
print(f"\nAll fields ({len(all_fields)}):")
print(sorted(all_fields))

# Save final
with open(DATA_FILE, "w") as f:
    json.dump(current, f, indent=2)
print(f"\nSaved to {DATA_FILE}")
