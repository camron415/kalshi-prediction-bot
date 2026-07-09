#!/usr/bin/env python3
"""Quick debug of shadow data fields"""
import json
from collections import Counter
from datetime import datetime

with open("/root/kalshi-bot/data/shadow_positions.json") as f:
    data = json.load(f)

resolved = data["resolved"]
yes_5097 = [t for t in resolved if t.get("side") == "YES" 
            and 50 <= (t.get("entry_price_cents") or int((t.get("entry_price") or 0)*100)) <= 97]
print(f"YES 50-97c: {len(yes_5097)}")

# Sample
for t in yes_5097[:3]:
    oa = t.get("opened_at")
    print(f"  opened_at={oa}, underlying guess from ticker={t.get('ticker','')[:30]}")

hours = Counter()
dates = Counter()
underlyings = Counter()
for t in yes_5097:
    oa = t.get("opened_at", "")
    if oa:
        try:
            dt = datetime.fromisoformat(oa.replace("Z", "+00:00"))
            hours[dt.hour] += 1
            dates[dt.strftime("%Y-%m-%d")] += 1
        except Exception as e:
            hours[-1] += 1
            print(f"  Parse error: {e} for {oa}")
    
    ticker = t.get("ticker", "").upper()
    cat = t.get("category", "").lower()
    if "BTC" in ticker or "bitcoin" in cat: ul = "BTC"
    elif "ETH" in ticker or "ether" in cat: ul = "ETH"
    elif "SOL" in ticker or "solana" in cat: ul = "SOL"
    elif "SPX" in ticker or "INX" in ticker or "sp500" in cat or "s&p" in cat or "INXD" in ticker: ul = "S&P"
    elif "NDX" in ticker or "COMP" in ticker or "nasdaq" in cat: ul = "NASDAQ"
    elif "TEMP" in ticker or "weather" in cat: ul = "Weather"
    else: ul = "Other"
    underlyings[ul] += 1

print(f"\nHours: {hours.most_common(10)}")
print(f"Dates: {dates.most_common(15)}")
print(f"Unique dates: {len(dates)}")
print(f"Underlyings: {underlyings.most_common()}")

# Why simulation fails: check a specific date+bucket
# Let's do a quick sim
from collections import defaultdict
bucket_counts = defaultdict(lambda: defaultdict(int))
for t in yes_5097:
    oa = t.get("opened_at", "")
    if oa:
        try:
            dt = datetime.fromisoformat(oa.replace("Z", "+00:00"))
            date = dt.strftime("%Y-%m-%d")
            bucket = f"{date}-{dt.hour//2}"
        except:
            bucket = "unknown-0"
    else:
        bucket = "unknown-0"
    
    ticker = t.get("ticker", "").upper()
    cat = t.get("category", "").lower()
    if "BTC" in ticker or "bitcoin" in cat: ul = "BTC"
    elif "ETH" in ticker or "ether" in cat: ul = "ETH"
    elif "SOL" in ticker or "solana" in cat: ul = "SOL"
    elif "SPX" in ticker or "INX" in ticker or "INXD" in ticker: ul = "S&P"
    elif "NDX" in ticker or "COMP" in ticker or "nasdaq" in cat: ul = "NASDAQ"
    elif "TEMP" in ticker or "weather" in cat: ul = "Weather"
    else: ul = "Other"
    
    bucket_counts[bucket][ul] += 1

# Show top buckets
print(f"\nTop 20 most crowded buckets:")
for bucket, uls in sorted(bucket_counts.items(), key=lambda x: -sum(x[1].values()))[:20]:
    total = sum(uls.values())
    parts = ", ".join(f"{k}:{v}" for k, v in sorted(uls.items(), key=lambda x: -x[1]))
    print(f"  {bucket}: {total} trades ({parts})")
