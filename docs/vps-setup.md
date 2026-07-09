# VPS Deployment Guide — Kalshi Bot Server + Remote GUI

This document covers deploying the Kalshi bot server to a Linux VPS so it runs
24/7, and configuring the desktop GUI to connect remotely.

---

## 1. VPS Provider Recommendations

| Provider | Minimum Plan | Monthly Cost | Notes |
| --- | --- | --- | --- |
| **DigitalOcean** | Basic Droplet (1 vCPU, 1 GB RAM) | $6/mo | Best for beginners; simple dashboard |
| **Hetzner** | CX22 (2 vCPU, 4 GB RAM) | €4.5/mo | Excellent value; EU or US datacenters |
| **Vultr** | Cloud Compute (1 vCPU, 1 GB RAM) | $6/mo | Global data center selection |
| **Linode (Akamai)** | Nanode (1 vCPU, 1 GB RAM) | $5/mo | Reliable; good US coverage |

**Recommended:** DigitalOcean or Hetzner. The bot is lightweight (< 100 MB RAM,
minimal CPU), so the cheapest tier works fine.

**OS:** Ubuntu 24.04 LTS (or 22.04 LTS). All instructions below assume Ubuntu.

---

## 2. Initial VPS Setup

### 2.1 Create the droplet / instance

- Choose Ubuntu 24.04 LTS, the smallest plan, and your closest region.
- Add your SSH key during creation.

### 2.2 First login & hardening

```bash
# SSH in
ssh root@YOUR_VPS_IP

# Update system
apt update && apt upgrade -y

# Create a non-root user
adduser kalshi
usermod -aG sudo kalshi

# Copy your SSH key to the new user
rsync --archive --chown=kalshi:kalshi ~/.ssh /home/kalshi/

# Log out and re-login as kalshi
exit
ssh kalshi@YOUR_VPS_IP
```

### 2.3 Firewall setup (UFW)

```bash
# Allow SSH
sudo ufw allow 22/tcp

# Allow the dashboard API port (9090 by default)
sudo ufw allow 9090/tcp

# Enable the firewall
sudo ufw enable
sudo ufw status
```

> **Security note:** For production, restrict port 9090 to your home IP only:
> ```bash
> sudo ufw allow from YOUR_HOME_IP to any port 9090 proto tcp
> ```

---

## 3. Install Rust on the VPS

```bash
# Install build dependencies
sudo apt install -y build-essential pkg-config libssl-dev

# Install Rust via rustup
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
source "$HOME/.cargo/env"

# Verify
rustc --version
cargo --version
```

---

## 4. Deploy the Bot Code

### Option A: Git clone (recommended)

```bash
# On VPS
cd ~
git clone https://github.com/YOUR_USER/Kalshi-Predictive-Bot.git
cd Kalshi-Predictive-Bot
```

### Option B: SCP/rsync from your Mac

```bash
# From your Mac
rsync -avz --exclude target/ --exclude .env \
  ~/Documents/Macbook-Documents/poly-bot/Kalshi-Predictive-Bot/ \
  kalshi@YOUR_VPS_IP:~/Kalshi-Predictive-Bot/
```

### 4.1 Set up environment variables

```bash
# On VPS
cd ~/Kalshi-Predictive-Bot
cp .env.example .env   # or create from scratch
nano .env

# Required variables (from your Mac's .env):
# KALSHI_API_KEY=...
# KALSHI_PRIVATE_KEY_PATH=...
# XAI_API_KEY=...
# DRY_RUN=0
# ALPHA_RUN=alpha9
# DASHBOARD_PORT=9090
# ... (copy all other needed env vars)
```

### 4.2 Build in release mode

```bash
cd ~/Kalshi-Predictive-Bot
cargo build --release --bin kalshi-predictive-bot
# This builds only the server binary (not the GUI, which stays on your Mac)
```

---

## 5. Run the Bot 24/7 with tmux

### 5.1 Install tmux

```bash
sudo apt install -y tmux
```

### 5.2 Start the bot in a tmux session

```bash
# Create a named session
tmux new-session -d -s bot

# Send the run command to the session
tmux send-keys -t bot 'cd ~/Kalshi-Predictive-Bot && cargo run --release --bin kalshi-predictive-bot 2>&1 | tee -a data/logs/vps-bot.log' Enter

# Attach to monitor
tmux attach -t bot

# Detach without stopping: Ctrl+B, then D
```

### 5.3 Auto-restart on crash (systemd)

For more robust operation, create a systemd service:

```bash
sudo nano /etc/systemd/system/kalshi-bot.service
```

Paste:

```ini
[Unit]
Description=Kalshi Predictive Trading Bot
After=network.target

[Service]
Type=simple
User=kalshi
WorkingDirectory=/home/kalshi/Kalshi-Predictive-Bot
EnvironmentFile=/home/kalshi/Kalshi-Predictive-Bot/.env
ExecStart=/home/kalshi/.cargo/bin/cargo run --release --bin kalshi-predictive-bot
Restart=always
RestartSec=10
StandardOutput=append:/home/kalshi/Kalshi-Predictive-Bot/data/logs/systemd-bot.log
StandardError=append:/home/kalshi/Kalshi-Predictive-Bot/data/logs/systemd-bot.log

[Install]
WantedBy=multi-user.target
```

Enable and start:

```bash
sudo systemctl daemon-reload
sudo systemctl enable kalshi-bot
sudo systemctl start kalshi-bot

# Check status
sudo systemctl status kalshi-bot

# View logs
journalctl -u kalshi-bot -f
```

---

## 6. Connect the GUI to the Remote VPS

### 6.1 Update the GUI to point to the VPS IP

On your Mac, run the GUI with the `--host` flag:

```bash
cd ~/Documents/Macbook-Documents/poly-bot/Kalshi-Predictive-Bot
cargo run --release --bin kalshi-gui -- --host YOUR_VPS_IP --port 9090
```

That's it — the GUI will connect to `http://YOUR_VPS_IP:9090` instead of
localhost.

### 6.2 SSH tunnel (more secure alternative)

Instead of exposing port 9090 publicly, you can tunnel through SSH:

```bash
# On your Mac — create an SSH tunnel
ssh -L 9090:127.0.0.1:9090 kalshi@YOUR_VPS_IP -N &

# Then run the GUI connecting to localhost (the tunnel forwards to VPS)
cargo run --release --bin kalshi-gui
# Default is already 127.0.0.1:9090, which goes through the tunnel
```

This way port 9090 never needs to be open on the firewall.

---

## 7. Adding API Key Authentication

For production, add a shared API key so only your GUI can access the server.

### 7.1 Server side

Add to your `.env`:

```
DASHBOARD_API_KEY=your-secret-key-here
```

In `src/api_server.rs`, add an Axum middleware extractor that checks the
`Authorization: Bearer <key>` header on every request:

```rust
use axum::extract::Request;
use axum::middleware::{self, Next};
use axum::response::Response;

async fn auth_middleware(req: Request, next: Next) -> Result<Response, StatusCode> {
    let expected = std::env::var("DASHBOARD_API_KEY").unwrap_or_default();
    if expected.is_empty() {
        return Ok(next.run(req).await);
    }
    let header = req.headers()
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    if header == format!("Bearer {}", expected) {
        Ok(next.run(req).await)
    } else {
        Err(StatusCode::UNAUTHORIZED)
    }
}

// In the router:
let app = Router::new()
    // ... routes ...
    .layer(middleware::from_fn(auth_middleware));
```

### 7.2 GUI side

Add the `--api-key` CLI flag and set it on all requests:

```rust
// In the HTTP client calls:
client.get(&url)
    .header("Authorization", format!("Bearer {}", api_key))
    .send().await
```

---

## 8. Updating the Bot on VPS

```bash
# SSH into VPS
ssh kalshi@YOUR_VPS_IP

# Pull latest code
cd ~/Kalshi-Predictive-Bot
git pull

# Rebuild
cargo build --release --bin kalshi-predictive-bot

# Restart
sudo systemctl restart kalshi-bot
# or, if using tmux:
tmux send-keys -t bot C-c
tmux send-keys -t bot 'cargo run --release --bin kalshi-predictive-bot 2>&1 | tee -a data/logs/vps-bot.log' Enter
```

---

## 9. Monitoring & Maintenance

### Log rotation

```bash
# Install logrotate config
sudo nano /etc/logrotate.d/kalshi-bot
```

```
/home/kalshi/Kalshi-Predictive-Bot/data/logs/*.log {
    daily
    rotate 14
    compress
    missingok
    notifempty
    copytruncate
}
```

### Disk usage

The bot's data directory (positions, fill stats, audit logs) is small. The
archive directory can grow over time. Clean up old archives periodically:

```bash
# Keep only last 30 days of archives
find ~/Kalshi-Predictive-Bot/data/archive -mtime +30 -delete
```

### Health check

You can curl the API from anywhere to verify the bot is running:

```bash
curl http://YOUR_VPS_IP:9090/api/dashboard | jq .last_updated
```

---

## 10. Quick Reference

| Task | Command |
| --- | --- |
| SSH to VPS | `ssh kalshi@YOUR_VPS_IP` |
| Start bot (tmux) | `tmux new -s bot` then `cargo run --release` |
| Attach to bot | `tmux attach -t bot` |
| Detach from bot | `Ctrl+B`, then `D` |
| Start bot (systemd) | `sudo systemctl start kalshi-bot` |
| Stop bot (systemd) | `sudo systemctl stop kalshi-bot` |
| View logs | `journalctl -u kalshi-bot -f` |
| Run GUI (local) | `cargo run --release --bin kalshi-gui` |
| Run GUI (remote) | `cargo run --release --bin kalshi-gui -- --host VPS_IP` |
| Run GUI (SSH tunnel) | `ssh -L 9090:127.0.0.1:9090 kalshi@VPS_IP -N &` then `cargo run --release --bin kalshi-gui` |
