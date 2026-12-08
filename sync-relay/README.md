# Lume Music — E2EE Sync Relay (Cloudflare Workers + D1)

Zero-knowledge encrypted playlist sync relay for Lume Music Desktop & iOS.
All encryption (`AES-256-GCM`) happens on the client using your 256-bit Sync Key — this Worker stores only opaque ciphertext, revision numbers, and a SHA-256 hash of the derived Bearer token.

## 1-Time Deployment (Cloudflare Free Tier)

```bash
cd sync-relay
npm install
npx wrangler login
npx wrangler d1 create lume-sync-db
```

Copy the `database_id` printed by `wrangler d1 create` into `wrangler.jsonc`, then run:

```bash
npm run db:migrate:remote
npm run deploy
```

Copy your deployed Worker URL (e.g. `https://lume-sync-relay.<your-subdomain>.workers.dev`) into **Lume Music Desktop → Settings → Cloud Playlist Sync**, click **Generate Sync Key**, and scan the QR code from **Lume Music iOS → Settings → Cloud Playlist Sync**.
