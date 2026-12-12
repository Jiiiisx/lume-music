/**
 * Lume Music — Zero-Knowledge E2EE Playlist Sync Relay (Cloudflare Workers + D1)
 *
 * Stores only client-encrypted AES-256-GCM ciphertext blobs keyed by a derived
 * SHA-256 vault ID, authenticated with a domain-separated Bearer token hash and
 * protected against concurrent overwrites via atomic D1 revision checks (`If-Match`).
 */

export interface Env {
  DB: D1Database;
}

interface VaultRow {
  vault_id: string;
  auth_hash: string;
  rev: number;
  updated_at: number;
  blob: string;
}

const MAX_BODY_BYTES = 1_572_864; // 1.5 MiB cap per vault payload
const VAULT_ID_RE = /^[0-9a-f]{64}$/;

function jsonResponse(
  body: unknown,
  status = 200,
  extraHeaders?: Record<string, string>
): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: {
      "Content-Type": "application/json; charset=utf-8",
      "Cache-Control": "no-store",
      "X-Content-Type-Options": "nosniff",
      ...extraHeaders,
    },
  });
}

function parseIfNoneMatchRev(header: string | null): number | null {
  if (!header) return null;
  for (const rawPart of header.split(",")) {
    const cleaned = rawPart.trim().replace(/^W\//i, "").replace(/^"+|"+$/g, "").trim();
    if (/^\d+$/.test(cleaned)) {
      const parsed = Number.parseInt(cleaned, 10);
      if (Number.isInteger(parsed) && parsed > 0) {
        return parsed;
      }
    }
  }
  return null;
}

function extractBearerToken(request: Request): string | null {
  const header = request.headers.get("Authorization");
  if (!header) return null;
  const match = header.match(/^Bearer\s+([A-Za-z0-9\-_=]+)$/);
  if (!match || match[1].length < 16 || match[1].length > 128) return null;
  return match[1];
}

async function sha256Hex(input: string): Promise<string> {
  const digest = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(input));
  return Array.from(new Uint8Array(digest))
    .map((b) => b.toString(16).padStart(2, "0"))
    .join("");
}

function hexToBytes(hex: string): Uint8Array {
  const out = new Uint8Array(hex.length / 2);
  for (let i = 0; i < out.length; i++) {
    out[i] = parseInt(hex.slice(i * 2, i * 2 + 2), 16);
  }
  return out;
}

function constantTimeHexEqual(a: string, b: string): boolean {
  if (a.length !== b.length || a.length === 0 || a.length % 2 !== 0) {
    return false;
  }
  const bytesA = hexToBytes(a);
  const bytesB = hexToBytes(b);
  return crypto.subtle.timingSafeEqual(bytesA, bytesB);
}

async function readBoundedText(request: Request, maxBytes: number): Promise<string | null> {
  const declared = request.headers.get("Content-Length");
  if (declared !== null) {
    const parsed = Number.parseInt(declared, 10);
    if (Number.isFinite(parsed) && parsed > maxBytes) {
      return null;
    }
  }
  const body = request.body;
  if (!body) return "";

  const reader = body.getReader();
  const chunks: Uint8Array[] = [];
  let total = 0;

  while (true) {
    const { done, value } = await reader.read();
    if (done) break;
    if (!value) continue;
    total += value.byteLength;
    if (total > maxBytes) {
      await reader.cancel();
      return null;
    }
    chunks.push(value);
  }

  const merged = new Uint8Array(total);
  let offset = 0;
  for (const chunk of chunks) {
    merged.set(chunk, offset);
    offset += chunk.byteLength;
  }
  return new TextDecoder().decode(merged);
}

async function handleGetVault(
  request: Request,
  env: Env,
  vaultId: string,
  tokenHash: string
): Promise<Response> {
  const meta = await env.DB.prepare(
    "SELECT vault_id, auth_hash, rev, updated_at FROM vaults WHERE vault_id = ?1"
  )
    .bind(vaultId)
    .first<Omit<VaultRow, "blob">>();

  if (!meta) {
    return jsonResponse({ error: "not_found" }, 404);
  }
  if (!constantTimeHexEqual(meta.auth_hash, tokenHash)) {
    return jsonResponse({ error: "unauthorized" }, 401);
  }

  const etag = `"${meta.rev}"`;
  const ifNoneMatchRev = parseIfNoneMatchRev(request.headers.get("If-None-Match"));
  if (ifNoneMatchRev !== null && ifNoneMatchRev === meta.rev) {
    return new Response(null, {
      status: 304,
      headers: {
        ETag: etag,
        "Cache-Control": "no-store",
        "X-Content-Type-Options": "nosniff",
      },
    });
  }

  const row = await env.DB.prepare(
    "SELECT rev, updated_at, blob FROM vaults WHERE vault_id = ?1"
  )
    .bind(vaultId)
    .first<Pick<VaultRow, "rev" | "updated_at" | "blob">>();

  if (!row) {
    return jsonResponse({ error: "not_found" }, 404);
  }

  return jsonResponse(
    {
      rev: row.rev,
      updatedAt: row.updated_at,
      blob: row.blob,
    },
    200,
    { ETag: `"${row.rev}"` }
  );
}

async function handlePutVault(
  request: Request,
  env: Env,
  vaultId: string,
  tokenHash: string
): Promise<Response> {
  const rawBody = await readBoundedText(request, MAX_BODY_BYTES);
  if (rawBody === null) {
    return jsonResponse({ error: "payload_too_large" }, 413);
  }

  let parsed: { blob?: unknown };
  try {
    parsed = JSON.parse(rawBody) as { blob?: unknown };
  } catch {
    return jsonResponse({ error: "invalid_json" }, 400);
  }

  if (typeof parsed.blob !== "string" || parsed.blob.trim().length < 20) {
    return jsonResponse({ error: "invalid_blob" }, 400);
  }

  const ifMatchRaw = request.headers.get("If-Match") ?? "0";
  const expectedRev = Number.parseInt(ifMatchRaw.replace(/"/g, "").trim(), 10);
  if (!Number.isInteger(expectedRev) || expectedRev < 0) {
    return jsonResponse({ error: "invalid_if_match" }, 400);
  }

  const nowMs = Date.now();

  if (expectedRev === 0) {
    // First-write TOFU creation (atomic via PRIMARY KEY constraint).
    const insertRes = await env.DB.prepare(
      `INSERT OR IGNORE INTO vaults (vault_id, auth_hash, rev, updated_at, blob)
       VALUES (?1, ?2, 1, ?3, ?4)`
    )
      .bind(vaultId, tokenHash, nowMs, parsed.blob)
      .run();

    if ((insertRes.meta.changes ?? 0) === 1) {
      return jsonResponse({ rev: 1, updatedAt: nowMs }, 200, { ETag: '"1"' });
    }

    // Vault already exists — verify token before returning 409 latest state.
    const existing = await env.DB.prepare(
      "SELECT vault_id, auth_hash, rev, updated_at, blob FROM vaults WHERE vault_id = ?1"
    )
      .bind(vaultId)
      .first<VaultRow>();
    if (!existing) {
      return jsonResponse({ error: "conflict_retry" }, 409);
    }
    if (!constantTimeHexEqual(existing.auth_hash, tokenHash)) {
      return jsonResponse({ error: "unauthorized" }, 401);
    }
    return jsonResponse(
      { rev: existing.rev, updatedAt: existing.updated_at, blob: existing.blob },
      409
    );
  }

  const existing = await env.DB.prepare(
    "SELECT vault_id, auth_hash, rev, updated_at, blob FROM vaults WHERE vault_id = ?1"
  )
    .bind(vaultId)
    .first<VaultRow>();

  if (!existing) {
    return jsonResponse({ error: "not_found" }, 404);
  }
  if (!constantTimeHexEqual(existing.auth_hash, tokenHash)) {
    return jsonResponse({ error: "unauthorized" }, 401);
  }

  // Atomic compare-and-swap on `rev` + `auth_hash`.
  const updateRes = await env.DB.prepare(
    `UPDATE vaults
     SET rev = rev + 1, updated_at = ?1, blob = ?2
     WHERE vault_id = ?3 AND rev = ?4 AND auth_hash = ?5`
  )
    .bind(nowMs, parsed.blob, vaultId, expectedRev, existing.auth_hash)
    .run();

  if ((updateRes.meta.changes ?? 0) === 1) {
    const newRev = expectedRev + 1;
    return jsonResponse({ rev: newRev, updatedAt: nowMs }, 200, { ETag: `"${newRev}"` });
  }

  const latest = await env.DB.prepare(
    "SELECT vault_id, auth_hash, rev, updated_at, blob FROM vaults WHERE vault_id = ?1"
  )
    .bind(vaultId)
    .first<VaultRow>();
  if (!latest || !constantTimeHexEqual(latest.auth_hash, tokenHash)) {
    return jsonResponse({ error: "unauthorized" }, 401);
  }
  return jsonResponse({ rev: latest.rev, updatedAt: latest.updated_at, blob: latest.blob }, 409);
}

export default {
  async fetch(request: Request, env: Env): Promise<Response> {
    try {
      const url = new URL(request.url);
      if (url.pathname === "/health" && request.method === "GET") {
        return jsonResponse({ ok: true });
      }

      const match = url.pathname.match(/^\/v1\/vault\/([0-9a-f]{64})$/);
      if (!match) {
        return jsonResponse({ error: "not_found" }, 404);
      }
      const vaultId = match[1];
      if (!VAULT_ID_RE.test(vaultId)) {
        return jsonResponse({ error: "invalid_vault_id" }, 400);
      }

      const bearer = extractBearerToken(request);
      if (!bearer) {
        return jsonResponse({ error: "unauthorized" }, 401);
      }
      const tokenHash = await sha256Hex(bearer);

      if (request.method === "GET") {
        return await handleGetVault(request, env, vaultId, tokenHash);
      }
      if (request.method === "PUT") {
        return await handlePutVault(request, env, vaultId, tokenHash);
      }

      return jsonResponse({ error: "method_not_allowed" }, 405);
    } catch (err) {
      console.error(
        JSON.stringify({
          event: "sync_relay_error",
          message: err instanceof Error ? err.message : String(err),
        })
      );
      return jsonResponse({ error: "internal_error" }, 500);
    }
  },
} satisfies ExportedHandler<Env>;
