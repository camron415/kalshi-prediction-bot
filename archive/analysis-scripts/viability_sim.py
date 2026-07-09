#!/usr/bin/env python3
"""Simulate viability filter gate-by-gate, with and without est_entry bug fix."""
import re, sys

log_file = sys.argv[1] if len(sys.argv) > 1 else "/root/kalshi-bot/data/logs/kalshi-bot-vps.log"

signals = {"YES_thresh": [], "NO_thresh": [], "YES_bucket": [], "NO_bucket": []}
with open(log_file) as f:
    for line in f:
        if "2026-04-03" not in line or "SIGNAL:" not in line:
            continue
        side = "YES" if "SIGNAL: YES" in line else "NO"
        after_sig = line.split("SIGNAL")[1][:80]
        is_bucket = "-B" in after_sig
        m = re.search(r"\$(\d+)\.(\d+)", line)
        if not m:
            continue
        price_cents = int(m.group(1)) * 100 + int(m.group(2))
        dm = re.search(r"dist=(\d+\.?\d*)%", line)
        dist_pct = float(dm.group(1)) if dm else 0
        key = f"{side}_{'bucket' if is_bucket else 'thresh'}"
        signals[key].append({"price": price_cents, "dist": dist_pct / 100.0})

def simulate(fix_bug=False, synthetic=False):
    results = {}
    for key, sigs in signals.items():
        side = key.split("_")[0]
        is_bucket = "bucket" in key
        total = len(sigs)
        if total == 0:
            continue
        killed = {"dist": 0, "fee": 0, "bucket": 0, "min_entry": 0}
        surviving = 0
        for s in sigs:
            eff_min_sd = 0.003  # both daily and hourly = 0.003 per .env
            eff_min_entry = 60  # MIN_ENTRY_PRICE=0.60, HOURLY_MIN_ENTRY_CENTS=60
            eff_bucket_min = 60  # BUCKET_MIN/HOURLY_BUCKET_MIN = 60
            if s["dist"] > 0 and s["dist"] < eff_min_sd:
                killed["dist"] += 1
                continue
            if synthetic:
                # Synthetic entry: use model-derived price instead of book
                # Model says prob = implied by price. Maker offset = 2¢
                if side == "YES":
                    est_entry = max(s["price"] - 2, eff_min_entry)
                else:
                    est_entry = max(100 - s["price"] - 2, eff_min_entry)
            elif side == "YES":
                est_entry = s["price"]
            else:
                if fix_bug:
                    est_entry = 100 - s["price"]
                else:
                    est_entry = s["price"]  # BUG
            if est_entry >= 99:
                killed["fee"] += 1
                continue
            if is_bucket:
                if side == "YES":
                    # BUCKET_YES_MIN_CENTS=70 (default), BUCKET_YES_MAX_CENTS=89
                    if est_entry < 70 or est_entry > 89:
                        killed["bucket"] += 1
                        continue
                else:
                    if est_entry < eff_bucket_min or est_entry > 95:
                        killed["bucket"] += 1
                        continue
            if est_entry < eff_min_entry:
                killed["min_entry"] += 1
                continue
            surviving += 1
        results[key] = {"total": total, "killed": killed, "surviving": surviving}
    return results

print("=" * 60)
print("SCENARIO 1: CURRENT CODE (with est_entry bug, min_entry=60)")
print("=" * 60)
total_survive = 0
r = simulate(fix_bug=False)
for key, v in r.items():
    print(f"\n{key} ({v['total']} signals):")
    for gate, count in v["killed"].items():
        if count > 0:
            print(f"  killed by {gate}: {count}")
    print(f"  SURVIVING: {v['surviving']}")
    total_survive += v["surviving"]
print(f"\nTOTAL SURVIVING: {total_survive}")

print("\n" + "=" * 60)
print("SCENARIO 2: est_entry BUG FIXED (only)")
print("=" * 60)
total_survive_fixed = 0
r2 = simulate(fix_bug=True)
for key, v in r2.items():
    print(f"\n{key} ({v['total']} signals):")
    for gate, count in v["killed"].items():
        if count > 0:
            print(f"  killed by {gate}: {count}")
    print(f"  SURVIVING: {v['surviving']}")
    total_survive_fixed += v["surviving"]
print(f"\nTOTAL SURVIVING: {total_survive_fixed}")
print(f"IMPACT vs current: +{total_survive_fixed - total_survive} signals")

print("\n" + "=" * 60)
print("SCENARIO 3: BUG FIXED + SYNTHETIC ENTRY (model-derived)")
print("=" * 60)
total_survive_syn = 0
r3 = simulate(fix_bug=True, synthetic=True)
for key, v in r3.items():
    print(f"\n{key} ({v['total']} signals):")
    for gate, count in v["killed"].items():
        if count > 0:
            print(f"  killed by {gate}: {count}")
    print(f"  SURVIVING: {v['surviving']}")
    total_survive_syn += v["surviving"]
print(f"\nTOTAL SURVIVING: {total_survive_syn}")
print(f"IMPACT vs current: +{total_survive_syn - total_survive} signals")
print(f"IMPACT vs bug-fixed-only: +{total_survive_syn - total_survive_fixed} signals")
