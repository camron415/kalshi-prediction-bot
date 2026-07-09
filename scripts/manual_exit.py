#!/usr/bin/env python3
"""
Manual maker exit script — places GTC post_only sell orders on Kalshi.
Usage: python3 manual_exit.py
"""

import base64
import json
import time
import sys
import requests
from cryptography.hazmat.primitives import serialization, hashes
from cryptography.hazmat.primitives.asymmetric import padding

# ── Config (from .env — see .env.example) ──
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from kalshi_config import kalshi_credentials

API_BASE = "https://api.elections.kalshi.com/trade-api/v2"
KEY_ID, KEY_PATH = kalshi_credentials()

# ── Exits to place ──
EXITS = [
    {
        "ticker": "KXSOLD-26FEB1717-T83.9999",
        "side": "yes",
        "contracts": 1,
        "description": "SOL ≥84 today — cutting loss",
    },
    {
        "ticker": "KXSOLD-26FEB2017-T84.9999",
        "side": "no",
        "contracts": 1,
        "description": "SOL <85 Friday — locking profit",
    },
]


def load_private_key():
    with open(KEY_PATH, "rb") as f:
        return serialization.load_pem_private_key(f.read(), password=None)


def sign_message(private_key, message: str) -> str:
    signature = private_key.sign(
        message.encode("utf-8"),
        padding.PSS(
            mgf=padding.MGF1(hashes.SHA256()),
            salt_length=padding.PSS.DIGEST_LENGTH,
        ),
        hashes.SHA256(),
    )
    return base64.b64encode(signature).decode("utf-8")


def api_request(private_key, method: str, path: str, body=None):
    url = f"{API_BASE}{path}"
    timestamp = str(int(time.time() * 1000))
    # Sign path WITHOUT query params
    sign_path = path.split("?")[0]
    msg = f"{timestamp}{method}/trade-api/v2{sign_path}"
    signature = sign_message(private_key, msg)

    headers = {
        "KALSHI-ACCESS-KEY": KEY_ID,
        "KALSHI-ACCESS-SIGNATURE": signature,
        "KALSHI-ACCESS-TIMESTAMP": timestamp,
        "Content-Type": "application/json",
    }

    if method == "GET":
        resp = requests.get(url, headers=headers, timeout=10)
    elif method == "POST":
        resp = requests.post(url, headers=headers, json=body, timeout=10)
    else:
        raise ValueError(f"Unknown method: {method}")

    if not resp.ok:
        print(f"  ❌ API error {resp.status_code}: {resp.text}")
        return None
    return resp.json()


def get_orderbook(private_key, ticker: str):
    """Get current bid/ask for a ticker."""
    # Use the market endpoint to get current prices
    path = f"/markets/{ticker}"
    data = api_request(private_key, "GET", path)
    if data:
        market = data.get("market", data)
        return {
            "yes_bid": market.get("yes_bid"),
            "yes_ask": market.get("yes_ask"),
            "no_bid": market.get("no_bid"),
            "no_ask": market.get("no_ask"),
        }
    return None


def place_maker_sell(private_key, ticker: str, side: str, price_cents: int, count: int):
    """Place a GTC + post_only sell order."""
    client_id = f"exit_{int(time.time())}_{ticker[-8:]}"

    body = {
        "ticker": ticker,
        "action": "sell",
        "side": side,
        "type": "limit",
        "count": count,
        "client_order_id": client_id,
        "time_in_force": "gtc",
        "post_only": True,
    }

    # Set the price on the correct side
    if side == "yes":
        body["yes_price"] = price_cents
    else:
        body["no_price"] = price_cents

    print(f"  📤 Placing SELL {side.upper()} {ticker} @{price_cents}¢ x{count} (post_only, GTC)")
    print(f"     client_order_id: {client_id}")

    result = api_request(private_key, "POST", "/portfolio/orders", body)
    if result:
        order = result.get("order", {})
        print(f"  ✅ Order placed: id={order.get('order_id')} status={order.get('status')} "
              f"filled={order.get('taker_fill_count', 0)}+{order.get('maker_fill_count', 0)}")
        return order
    return None


def main():
    print("=" * 60)
    print("  Kalshi Manual Maker Exit")
    print("=" * 60)

    private_key = load_private_key()
    print("✓ Private key loaded\n")

    for exit_info in EXITS:
        ticker = exit_info["ticker"]
        side = exit_info["side"]
        contracts = exit_info["contracts"]
        desc = exit_info["description"]

        print(f"── {ticker} ({desc}) ──")

        # Get current orderbook
        book = get_orderbook(private_key, ticker)
        if not book:
            print(f"  ❌ Could not fetch orderbook, skipping\n")
            continue

        print(f"  Book: yes_bid={book['yes_bid']}¢ yes_ask={book['yes_ask']}¢ "
              f"no_bid={book['no_bid']}¢ no_ask={book['no_ask']}¢")

        # For maker sell: post at the current ASK (or bid+1) to rest on the book
        # Selling YES: we want to sell at yes_ask (highest we can get as maker)
        # Selling NO: we want to sell at no_ask
        if side == "yes":
            # Sell YES at the ask price (maker = we post, someone takes)
            # Actually for maker sell, we want to post at the bid to get filled quickly
            # but post_only means we can't cross. So post at yes_bid to get filled.
            sell_price = book["yes_bid"]
            if sell_price is None or sell_price <= 0:
                print(f"  ❌ No valid bid price, skipping\n")
                continue
        else:
            sell_price = book["no_bid"]
            if sell_price is None or sell_price <= 0:
                print(f"  ❌ No valid bid price, skipping\n")
                continue

        print(f"  → Selling {side.upper()} at bid = {sell_price}¢ (maker, 0 fees)")

        # Confirm
        response = input(f"  ⚠️  Proceed with SELL {side.upper()} {ticker} @{sell_price}¢ x{contracts}? [y/N] ")
        if response.lower() != "y":
            print(f"  ⏭ Skipped\n")
            continue

        order = place_maker_sell(private_key, ticker, side, sell_price, contracts)
        if order:
            status = order.get("status", "unknown")
            if status == "executed":
                print(f"  🎉 Filled immediately!\n")
            elif status == "resting":
                print(f"  ⏳ Resting on book — will fill when a buyer takes it\n")
            else:
                print(f"  ℹ️  Status: {status}\n")
        print()

    print("=" * 60)
    print("  Done! Check Kalshi app for order status.")
    print("=" * 60)


if __name__ == "__main__":
    main()
