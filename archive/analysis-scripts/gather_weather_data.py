#!/usr/bin/env python3
"""Gather all weather shadow trade data from VPS into a single consolidated file."""
import json
import subprocess
import os

PREFIXES = ("KXHIGH", "KXLOWT", "KXSNOW")
VPS = os.environ.get("VPS_SSH_TARGET", "").strip()
if not VPS:
    raise SystemExit("Set VPS_SSH_TARGET in .env (e.g. user@your-vps-host)")
LOCAL_DATA = "data"
OUTPUT = "data/weather_shadow_all.json"

def is_weather(ticker):
    return any(ticker.startswith(p) for p in PREFIXES)

def ssh_cmd(cmd, timeout=30):
    result = subprocess.run(
        ["ssh", "-o", "ConnectTimeout=15", VPS, cmd],
        capture_output=True, text=True, timeout=timeout
    )
    return result.stdout

def scp_file(remote, local, timeout=30):
    subprocess.run(
        ["scp", "-o", "ConnectTimeout=15", f"{VPS}:{remote}", local],
        capture_output=True, timeout=timeout
    )

def load_positions_from_json(filepath):
    """Load weather positions from a shadow_positions JSON file."""
    try:
        with open(filepath) as f:
            data = json.load(f)
        positions = data if isinstance(data, list) else data.get("positions", [])
        return [p for p in positions if is_weather(p.get("ticker", ""))]
    except Exception as e:
        print(f"  Error loading {filepath}: {e}")
        return []

def load_from_jsonl(filepath):
    """Load weather entries from shadow_trades.jsonl."""
    entries = []
    try:
        with open(filepath) as f:
            for line in f:
                try:
                    d = json.loads(line.strip())
                    if is_weather(d.get("ticker", "")):
                        entries.append(d)
                except:
                    pass
    except Exception as e:
        print(f"  Error loading {filepath}: {e}")
    return entries

def make_key(pos):
    """Unique key to deduplicate positions."""
    ticker = pos.get("ticker", "")
    side = pos.get("side", "")
    opened = pos.get("opened_at", pos.get("entry_time", ""))[:19]
    return f"{ticker}|{side}|{opened}"

def main():
    all_positions = {}  # key -> position
    
    # 1. Pull current shadow_positions.json from VPS
    print("=== Pulling current VPS shadow_positions.json ===")
    scp_file("/root/kalshi-bot/data/shadow_positions.json", "/tmp/vps_shadow_current.json")
    weather = load_positions_from_json("/tmp/vps_shadow_current.json")
    print(f"  Found {len(weather)} weather trades in current VPS file")
    for p in weather:
        key = make_key(p)
        all_positions[key] = p
    
    # 2. Pull shadow_trades.jsonl from VPS
    print("\n=== Pulling VPS shadow_trades.jsonl ===")
    scp_file("/root/kalshi-bot/data/shadow_trades.jsonl", "/tmp/vps_shadow_trades.jsonl")
    jsonl_entries = load_from_jsonl("/tmp/vps_shadow_trades.jsonl")
    print(f"  Found {len(jsonl_entries)} weather entries in JSONL")
    for p in jsonl_entries:
        key = make_key(p)
        # JSONL entries may have different fields - prefer positions JSON if we already have it
        if key not in all_positions:
            all_positions[key] = p
        else:
            # Merge any extra fields from JSONL into existing
            existing = all_positions[key]
            for k, v in p.items():
                if k not in existing or existing[k] is None:
                    existing[k] = v
    
    # 3. Pull all backup files from VPS
    print("\n=== Checking VPS backup files ===")
    try:
        backup_list = ssh_cmd("ls -1 /root/kalshi-bot/data/shadow_positions*.json /root/kalshi-bot/data/backups/shadow_positions*.json 2>/dev/null")
        backup_files = [f.strip() for f in backup_list.strip().split("\n") if f.strip()]
        print(f"  Found {len(backup_files)} backup files")
        
        for i, remote_path in enumerate(backup_files):
            local_path = f"/tmp/vps_backup_{i}.json"
            scp_file(remote_path, local_path)
            weather = load_positions_from_json(local_path)
            new_count = 0
            for p in weather:
                key = make_key(p)
                if key not in all_positions:
                    all_positions[key] = p
                    new_count += 1
                else:
                    # Merge fields
                    existing = all_positions[key]
                    for k, v in p.items():
                        if k not in existing or existing[k] is None:
                            existing[k] = v
            print(f"  {os.path.basename(remote_path)}: {len(weather)} weather ({new_count} new)")
    except Exception as e:
        print(f"  Error with backups: {e}")

    # 4. Check for any additional backup directories on VPS
    print("\n=== Checking VPS for additional data directories ===")
    try:
        extra_dirs = ssh_cmd("find /root/kalshi-bot/data -name '*.json' -path '*shadow*' -o -name '*.json' -path '*backup*' 2>/dev/null | head -50")
        extra_files = [f.strip() for f in extra_dirs.strip().split("\n") if f.strip() and f.strip() not in backup_files]
        for i, remote_path in enumerate(extra_files):
            local_path = f"/tmp/vps_extra_{i}.json"
            try:
                scp_file(remote_path, local_path)
                weather = load_positions_from_json(local_path)
                new_count = 0
                for p in weather:
                    key = make_key(p)
                    if key not in all_positions:
                        all_positions[key] = p
                        new_count += 1
                if new_count > 0:
                    print(f"  {os.path.basename(remote_path)}: {new_count} new weather trades")
            except:
                pass
    except Exception as e:
        print(f"  Error: {e}")

    # 5. Check local data files
    print("\n=== Checking local data files ===")
    local_files = []
    for root, dirs, files in os.walk(LOCAL_DATA):
        for fname in files:
            if fname.endswith(".json") and "shadow" in fname.lower():
                local_files.append(os.path.join(root, fname))
    
    # Also check root level
    for fname in os.listdir("."):
        if fname.endswith(".json") and "weather" in fname.lower():
            local_files.append(fname)
    
    for filepath in local_files:
        weather = load_positions_from_json(filepath)
        new_count = 0
        for p in weather:
            key = make_key(p)
            if key not in all_positions:
                all_positions[key] = p
                new_count += 1
            else:
                existing = all_positions[key]
                for k, v in p.items():
                    if k not in existing or existing[k] is None:
                        existing[k] = v
        if weather:
            print(f"  {filepath}: {len(weather)} weather ({new_count} new)")
    
    # 6. Summary and save
    positions_list = list(all_positions.values())
    resolved = [p for p in positions_list if p.get("status") == "resolved"]
    open_trades = [p for p in positions_list if p.get("status") != "resolved"]
    
    # Collect dates
    all_dates = set()
    for p in positions_list:
        d = (p.get("opened_at") or p.get("entry_time") or "")[:10]
        if d:
            all_dates.add(d)
    
    print(f"\n{'='*60}")
    print(f"TOTAL UNIQUE WEATHER TRADES: {len(positions_list)}")
    print(f"  Resolved: {len(resolved)}")
    print(f"  Open/Active: {len(open_trades)}")
    print(f"  Date range: {sorted(all_dates)}")
    
    # Breakdown by type
    high_count = sum(1 for p in positions_list if p.get("ticker","").startswith("KXHIGH"))
    low_count = sum(1 for p in positions_list if p.get("ticker","").startswith("KXLOWT"))
    snow_count = sum(1 for p in positions_list if p.get("ticker","").startswith("KXSNOW"))
    print(f"  High temp: {high_count}, Low temp: {low_count}, Snow: {snow_count}")
    
    # Side breakdown
    yes_count = sum(1 for p in positions_list if p.get("side") == "YES")
    no_count = sum(1 for p in positions_list if p.get("side") == "NO")
    print(f"  YES side: {yes_count}, NO side: {no_count}")
    
    # Save
    os.makedirs(os.path.dirname(OUTPUT), exist_ok=True)
    with open(OUTPUT, "w") as f:
        json.dump({"positions": positions_list, "metadata": {
            "total": len(positions_list),
            "resolved": len(resolved),
            "open": len(open_trades),
            "dates": sorted(all_dates),
            "gathered_at": "2026-04-04",
            "sources": "VPS current + JSONL + backups + local archives"
        }}, f, indent=2)
    print(f"\nSaved to {OUTPUT}")
    
    # Also list all unique field names across all positions
    all_fields = set()
    for p in positions_list:
        all_fields.update(p.keys())
    print(f"\nAll fields present ({len(all_fields)}): {sorted(all_fields)}")

if __name__ == "__main__":
    main()
