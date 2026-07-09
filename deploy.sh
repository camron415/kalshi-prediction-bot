#!/bin/bash
# ═══════════════════════════════════════════════════════════
#  Kalshi Bot — Deploy to VPS
#  Usage: ./deploy.sh [code|env|data|logs|status|restart|stop]
# ═══════════════════════════════════════════════════════════
set -e

VPS="vps"  # SSH alias (defined in ~/.ssh/config)
REMOTE_DIR="/root/kalshi-bot"
LOCAL_DIR="$(cd "$(dirname "$0")" && pwd)"

case "${1:-code}" in
  code)
    echo "📦 Pushing code to VPS..."
    cd "$LOCAL_DIR"
    git add -A
    git diff --cached --quiet && echo "No changes to commit." && exit 0
    read -p "Commit message: " msg
    git commit -m "${msg:-update}"
    git push vps main
    echo "✅ Code pushed + built + bot restarted on VPS"
    ;;

  env)
    echo "🔑 Syncing .env to VPS..."
    rsync -avz "$LOCAL_DIR/.env" "$VPS:$REMOTE_DIR/.env"
    # Fix the key path for VPS
    ssh "$VPS" "sed -i 's|KALSHI_PRIVATE_KEY_PATH=.*|KALSHI_PRIVATE_KEY_PATH=$REMOTE_DIR/kalshi-key.txt|' $REMOTE_DIR/.env"
    echo "✅ .env synced (key path auto-fixed)"
    echo "⚠️  Run './deploy.sh restart' to apply changes"
    ;;

  data)
    echo "📊 Syncing data files to VPS..."
    rsync -avz --progress \
      "$LOCAL_DIR/data/shadow_positions.json" \
      "$LOCAL_DIR/data/positions.json" \
      "$LOCAL_DIR/data/cooldowns.json" \
      "$LOCAL_DIR/data/fill_stats.json" \
      "$LOCAL_DIR/data/trade_ledger.jsonl" \
      "$VPS:$REMOTE_DIR/data/"
    echo "✅ Data files synced"
    ;;

  pull-data)
    echo "📥 Pulling data from VPS to local..."
    rsync -avz --progress \
      "$VPS:$REMOTE_DIR/data/shadow_positions.json" \
      "$VPS:$REMOTE_DIR/data/positions.json" \
      "$VPS:$REMOTE_DIR/data/trade_ledger.jsonl" \
      "$LOCAL_DIR/data/"
    echo "✅ Data pulled from VPS"
    ;;

  logs)
    echo "📋 Tailing VPS bot logs (Ctrl+C to stop)..."
    ssh "$VPS" "tail -f $REMOTE_DIR/data/logs/kalshi-bot-vps.log"
    ;;

  status)
    echo "🔍 Bot status on VPS:"
    ssh "$VPS" "systemctl status kalshi-bot 2>&1 | head -15; echo '---'; tail -5 $REMOTE_DIR/data/logs/kalshi-bot-vps.log"
    ;;

  restart)
    echo "🔄 Restarting bot on VPS..."
    ssh "$VPS" "systemctl restart kalshi-bot && sleep 2 && systemctl status kalshi-bot | head -10"
    echo "✅ Bot restarted"
    ;;

  stop)
    echo "🛑 Stopping bot on VPS..."
    ssh "$VPS" "systemctl stop kalshi-bot"
    echo "✅ Bot stopped"
    ;;

  *)
    echo "Usage: ./deploy.sh [command]"
    echo ""
    echo "Commands:"
    echo "  code       Push code changes, rebuild & restart (default)"
    echo "  env        Sync .env file to VPS"
    echo "  data       Push local data files to VPS"
    echo "  pull-data  Pull VPS data files to local (for analysis)"
    echo "  logs       Tail live bot logs on VPS"
    echo "  status     Show bot status + recent logs"
    echo "  restart    Restart bot on VPS"
    echo "  stop       Stop bot on VPS"
    ;;
esac
