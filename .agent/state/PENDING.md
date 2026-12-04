# Pending, Blocked & External-Activation Queue — LBAP v5.0

Track anything temporarily blocked, deferred to a later milestone, or requiring user-supplied external accounts/credentials at runtime.

## Active Blockers

*(None)*

## External Provider Activations (Implement Full Adapters + Contract/Mock Tests Regardless)

| Capability | Milestone | User Requirement to Activate | Local Built-In Default |
|---|---|---|---|
| Residential / Mobile Proxies | M2 | Third-party proxy provider account & credentials | Direct connection + BYO HTTP/S/SOCKS5 proxy |
| Browser Use On-Prem Stealth Build | M2 | Commercial Browser Use stealth license/API activation | Pinned standard Chromium + fingerprint profile |
| Automated CAPTCHA Solver | M2 | Third-party or self-hosted solver provider credentials | Built-in challenge detection + human takeover |
| 1Password Integration | M3 | 1Password account + CLI/Connect token | Built-in OS keyring + Argon2id/XChaCha20 vault + TOTP |
| OAuth Connected Apps (Gmail/Slack/GitHub) | M3 | User's own OAuth client ID/secret or self-hosted connector | Browser agent + generic REST/MCP connectors |
| Stripe Link / Agentcard / Evervault | M4 | Eligible merchant/provider accounts & keys | Local approval engine (no raw PAN/CVV stored) |
| Public Internet Share URL | M2/M4 | User-owned reverse proxy / Cloudflare Tunnel / Tailscale | Localhost & authenticated LAN Web Control Plane |
