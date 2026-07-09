#!/usr/bin/env python3
"""Analyze shadow trades for side-flipping patterns."""
import json, sys

data = {}
with open(sys.argv[1]) as f:
    for line in f:
        try:
            d = json.loads(line)
            t = d.get("ticker","")
            entry_time = d.get("entry_time", d.get("opened_at",""))
            if "2026-04-03" not in entry_time:
                continue
            side = d.get("side","?")
            pnl = d.get("pnl",0)
            entry_price = d.get("entry_price", d.get("est_entry",0))
            if t not in data:
                data[t] = []
            data[t].append({"side": side, "pnl": pnl, "entry": entry_price, "time": entry_time})
        except:
            pass

# Tickers with BOTH sides
both = 0
yes_pnl = no_pnl = 0.0
yes_w = yes_l = no_w = no_l = 0
for t in sorted(data.keys()):
    sides = set(e["side"] for e in data[t])
    if len(sides) > 1:
        both += 1
        for e in data[t]:
            s = e["side"]
            p = e["pnl"]
            if s == "YES":
                yes_pnl += p
                if p > 0: yes_w += 1
                else: yes_l += 1
            else:
                no_pnl += p
                if p > 0: no_w += 1
                else: no_l += 1
            if both <= 15:
                print("  %s | %s | entry=%.2f | pnl=$%.2f" % (t, s, e["entry"], p))
        if both <= 15:
            print()

print("Tickers with BOTH sides in shadow: %d" % both)
print("  YES on flipped: %dW/%dL = $%.2f" % (yes_w, yes_l, yes_pnl))
print("  NO on flipped:  %dW/%dL = $%.2f" % (no_w, no_l, no_pnl))
print("  Net if we had BOTH: $%.2f" % (yes_pnl + no_pnl))
print("  Net if YES-only on flipped: $%.2f" % yes_pnl)
print("  Net if NO-only on flipped: $%.2f" % no_pnl)
print()

# ALL shadow today - side breakdown
ty_w = ty_l = tn_w = tn_l = 0
ty_pnl = tn_pnl = 0.0
for t in data:
    for e in data[t]:
        s = e["side"]
        p = e["pnl"]
        if s == "YES":
            ty_pnl += p
            if p > 0: ty_w += 1
            else: ty_l += 1
        else:
            tn_pnl += p
            if p > 0: tn_w += 1
            else: tn_l += 1
print("ALL SHADOW TODAY:")
print("  YES: %dW/%dL = $%.2f (%.1f%% WR)" % (ty_w, ty_l, ty_pnl, 100*ty_w/(ty_w+ty_l) if (ty_w+ty_l) else 0))
print("  NO:  %dW/%dL = $%.2f (%.1f%% WR)" % (tn_w, tn_l, tn_pnl, 100*tn_w/(tn_w+tn_l) if (tn_w+tn_l) else 0))
print("  Total: $%.2f" % (ty_pnl + tn_pnl))
