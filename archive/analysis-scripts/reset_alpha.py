#!/usr/bin/env python3
"""
Reset data files for a new alpha run.
Usage: python3 reset_alpha.py [alpha_name]

This clears:
  - positions.json: removes closed + resolved positions & closed_positions archive
  - scoreboard.txt: emptied
  - fill_stats.json: zeroed
  - cooldowns.json: emptied
  - .env: updates ALPHA_RUN

It preserves:
  - Any OPEN positions (re-tagged to new alpha)
  - all_time_pnl (cumulative across runs)
  - All archive/ data (untouched)
  - Trade ledger (untouched)
"""
import json
import sys
import os
import shutil
from datetime import datetime

os.chdir(os.path.dirname(os.path.abspath(__file__)))

# Determine new alpha name
if len(sys.argv) > 1:
    new_alpha = sys.argv[1]
else:
    # Read current ALPHA_RUN and increment
    with open(".env") as f:
        env = f.read()
    for line in env.splitlines():
        if line.startswith("ALPHA_RUN="):
            current = line.split("=", 1)[1].strip()
            # Try to extract number and increment
            import re
            m = re.search(r'(\d+)$', current)
            if m:
                num = int(m.group(1)) + 1
                new_alpha = re.sub(r'\d+$', str(num), current)
            else:
                new_alpha = current + "_next"
            break
    else:
        new_alpha = "alpha1"

print(f"=== Resetting for {new_alpha} ===\n")

# 1. Archive current data
ts = datetime.utcnow().strftime("%Y-%m-%dT%H-%M-%S")
archive_dir = f"data/archive/{ts}"
os.makedirs(archive_dir, exist_ok=True)

for f in ["positions.json", "scoreboard.txt", "fill_stats.json", "cooldowns.json"]:
    src = f"data/{f}"
    if os.path.exists(src):
        shutil.copy2(src, f"{archive_dir}/{f}")
shutil.copy2(".env", f"{archive_dir}/.env")
print(f"  Archived current data → {archive_dir}/")

# 2. Reset positions.json
#    - Keep OPEN positions (re-tagged)
#    - Clear closed_positions archive  <-- THIS WAS THE BUG
#    - Clear resolved/closed from positions map
#    - Preserve all_time_pnl
with open("data/positions.json") as f:
    d = json.load(f)

kept = {}
removed = 0
for k, v in d.get("positions", {}).items():
    if v.get("status") == "open":
        v["alpha_run"] = new_alpha
        kept[k] = v
        print(f"  Keeping open position: {k}")
    else:
        removed += 1

d["positions"] = kept
d["closed_positions"] = []  # CRITICAL: clear the archive too!
d["alpha_run"] = new_alpha
d["daily_realized_pnl"] = 0.0
d["trading_date"] = datetime.utcnow().strftime("%Y-%m-%d")

with open("data/positions.json", "w") as f:
    json.dump(d, f, indent=2)
print(f"  positions.json: kept {len(kept)}, removed {removed} resolved, cleared closed_positions archive")
print(f"  all_time_pnl preserved: ${d.get('all_time_pnl', 0):.2f}")

# 3. Reset scoreboard
with open("data/scoreboard.txt", "w") as f:
    f.write("")
print("  scoreboard.txt: cleared")

# 4. Reset fill stats
if os.path.exists("data/fill_stats.json"):
    with open("data/fill_stats.json") as f:
        stats = json.load(f)
    for k in stats:
        if isinstance(stats[k], (int, float)):
            stats[k] = 0
        elif isinstance(stats[k], list):
            stats[k] = []
        elif isinstance(stats[k], dict):
            for sk in stats[k]:
                if isinstance(stats[k][sk], (int, float)):
                    stats[k][sk] = 0
                elif isinstance(stats[k][sk], list):
                    stats[k][sk] = []
    with open("data/fill_stats.json", "w") as f:
        json.dump(stats, f, indent=2)
print("  fill_stats.json: zeroed")

# 5. Reset cooldowns
with open("data/cooldowns.json", "w") as f:
    f.write("{}")
print("  cooldowns.json: cleared")

# 6. Update .env ALPHA_RUN
with open(".env") as f:
    env = f.read()
new_env = []
for line in env.splitlines():
    if line.startswith("ALPHA_RUN="):
        new_env.append(f"ALPHA_RUN={new_alpha}")
    else:
        new_env.append(line)
with open(".env", "w") as f:
    f.write("\n".join(new_env) + "\n")
print(f"  .env: ALPHA_RUN={new_alpha}")

print(f"\n✅ Ready for {new_alpha}!")
print(f"   Launch: caffeinate -is cargo run --release 2>&1 | tee -a data/logs/kalshi-bot-live-{new_alpha}")
